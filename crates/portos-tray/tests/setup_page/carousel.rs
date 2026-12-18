use super::*;

/// `GET path` from the droid's page server (its `avatar-url`).
fn droid_get(home: &TestHome, path: &str) -> (u16, Vec<u8>) {
    let url = std::fs::read_to_string(home.home.instance_data_dir("agent").join("avatar-url")).unwrap();
    let rest = url.trim().strip_prefix("http://").unwrap();
    let (host, query) = rest.split_once('/').unwrap();
    let token = query.split_once("t=").unwrap().1;
    let mut stream = TcpStream::connect(host).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    write!(stream, "GET {path}?t={token} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n").unwrap();
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply).unwrap();
    let split = reply.windows(4).position(|w| w == b"\r\n\r\n").expect("an HTTP reply");
    let head = String::from_utf8_lossy(&reply[..split]).into_owned();
    let status = head.split_whitespace().nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
    (status, reply[split + 4..].to_vec())
}

/// A dot moves the carousel to Claudia; her first line pops up and plays,
/// its × dismisses it, and a click on her says her next line with a wave.
fn claudia_says_her_lines(page: &mut Cdp) {
    let toast = "document.querySelector('#toasts .toast')";
    // A dot changes the slide: Claudia, her character pack drawn as the
    // droid draws it (through its loader). Her first line
    // replaces the droid's and plays.
    text(page, "document.querySelectorAll('#dots button')[0].click()");
    assert_eq!(text(page, "document.getElementById('agent-name').textContent"), "Claudia");
    assert_eq!(text(page, "document.querySelector('#dots [aria-selected=true]').getAttribute('aria-label')"), "Claudia");
    until(page, "document.getElementById('stage').dataset.ready === 'claudia'", Duration::from_secs(30));
    // She rests listening (her pose, poses.js), or speaks her line.
    let states = "window.fakeCharacter.states.every((s) => s.animation === 'Ear' || s.animation === 'Talk')";
    assert_eq!(text(page, states), true, "listening, or speaking her line");
    assert_eq!(text(page, "document.querySelectorAll('#stage .fake-character').length"), 1);
    assert_eq!(text(page, "document.getElementById('next').disabled"), false, "she can be chosen");
    // The first slide does not wait for the other characters: no model was
    // fetched before she was drawn.
    let models = "performance.getEntriesByType('resource').filter((r) => r.name.endsWith('/model.vrm')).length";
    assert_eq!(text(page, models), 0);
    until(page, &format!("{toast}?.dataset.agent === 'claudia' && {toast}.dataset.played === 'true'"), Duration::from_secs(20));
    assert_eq!(text(page, "document.querySelectorAll('#toasts .toast').length"), 1, "one line at a time");
    until(page, "window.fakeCharacter.states.some((s) => s.animation === 'Talk')", Duration::from_secs(10));

    // Its × dismisses it and stops the line.
    text(page, &format!("{toast}.querySelector('.dismiss').click()"));
    until(page, "!document.querySelector('#toasts .toast')", Duration::from_secs(5));
    until(page, "window.fakeCharacter.states.at(-1).animation === 'Ear'", Duration::from_secs(5));
    assert_eq!(text(page, "document.getElementById('player').paused"), true);
    assert_eq!(text(page, "document.getElementById('toast-live').textContent"), "");

    // A click on her says her next line, with a gesture (a wave: her pack's
    // `Hello`), her mouth moving with it. A second click straight after is
    // the same click.
    assert_eq!(text(page, "document.getElementById('hi').getAttribute('aria-label')"), "Say hi to Claudia");
    text(page, "document.getElementById('hi').click(); document.getElementById('hi').click()");
    assert_eq!(text(page, "document.getElementById('carousel').dataset.says"), "1");
    assert_eq!(text(page, "document.getElementById('carousel').dataset.emote"), "wave");
    assert_eq!(text(page, "window.fakeCharacter.gestures"), json!(["Hello"]));
    assert_eq!(text(page, &format!("{toast}.dataset.line")), "1");
    until(page, &format!("{toast}.dataset.played === 'true'"), Duration::from_secs(20));
    until(page, "window.fakeCharacter.loudest > 0", Duration::from_secs(10));
}

#[test]
fn the_carousel_lists_the_agents_plays_a_sample_and_chooses_one() {
    let Some(exe) = browser::find_or_skip("the_carousel_lists_the_agents_plays_a_sample_and_chooses_one") else { return };
    let th = home_with_droid();
    let _stop = StopDaemon(&th);
    let cli = Cli { exe: workspace_bin("portos"), home_arg: Some(th.path().to_owned()), home: th.path().to_owned() };

    // The tray's start, as the window shows it: each step, then ready.
    let mut stages = vec![];
    let report = tray::ensure_with(&cli, POLL, &mut |stage| stages.push(stage.as_str()));
    assert_eq!(stages, ["daemon", "droid"]);
    let boot = page::started(&report);
    assert_eq!(boot, json!({"boot": {"stage": "ready"}}), "{report:?}");

    // An installation with two agents' characters: Shibu's, a tiny VRM, and
    // Claudia's, the tests' fake character pack.
    let install = th.path().join("install").join("agents");
    std::fs::create_dir_all(install.join("shibu")).unwrap();
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../portos-agent/tests/fixtures/character");
    portos_agent::character::install(&portos_agent::character::check(&fixture).unwrap(), &install.join("claudia")).unwrap();
    let model = install.join("shibu").join("model.vrm");
    let fixture = portos_agent::vrm::sample("VRM");
    std::fs::write(&model, &fixture).unwrap();
    let tray = Arc::new(Tray {
        cli: cli.clone(),
        home: th.home.clone(),
        agents: Agents::new(Some(install)),
        boot,
        commands: Mutex::new(vec![]),
        files: vec![],
        state: None,
        opened: Mutex::new(vec![]),
    });
    let server = Server::start(tray.clone());

    let dir = th.path().join("browser");
    let browser = Browser::launch(&exe, &dir.join("profile"), &dir.join("browser.log"), &[]);
    let mut page = browser.page();
    page.open_with(IPC, &format!("http://127.0.0.1:{}/setup.html?view=agents", server.port)).unwrap();

    assert_carousel_navigation(&mut page);

    choose_shibu(&mut page, &th, &tray, &model);

    // The droid restarted with Shibu's model, and serves it to its window.
    let (status, body) = droid_get(&th, "/v1/model.vrm");
    assert_eq!(status, 200);
    assert_eq!(body, fixture);
    // Chosen again, the page says she is the agent now.
    let state = tray.command(r#"{"cmd":"refresh"}"#);
    assert_eq!(state["agents"]["current"], "shibu");

    drop(page);
    drop(browser);
    drop(server);
}

fn assert_carousel_navigation(page: &mut Cdp) {
    // The carousel lists every agent, one dot each under the character,
    // and starts at the droid's face: the droid has no model yet. The
    // header has no subtitle, and there is no list of lines.
    until(page, "document.querySelectorAll('#dots button').length === 5", Duration::from_secs(30));
    let names = text(page, "[...document.querySelectorAll('#dots button')].map((b) => b.getAttribute('aria-label'))");
    assert_eq!(names, json!(["Claudia", "Vita", "Shibu", "Shino", "Droid"]));
    assert_eq!(text(page, "document.querySelectorAll('.dots, [role=tablist]').length"), 1, "one dot indicator");
    assert_eq!(text(page, "document.getElementById('agent-name').textContent"), "Droid");
    assert_eq!(text(page, "document.getElementById('agent-current').hidden"), false, "the droid is the agent now");
    assert_eq!(text(page, "document.getElementById('carousel').getAttribute('aria-roledescription')"), "carousel");
    has_one_header(page, "Choose your agent", "Choose your agent");
    assert_eq!(text(page, "!!document.querySelector('#lines, #agent-voice, ul.lines')"), false, "no list of lines");
    keeps_to_the_type_scale(page, "Choose your agent");

    // The droid's first line pops up under its face, is said in its voice,
    // and is told to a screen reader (politely).
    let toast = "document.querySelector('#toasts .toast')";
    until(page, &format!("{toast}?.dataset.agent === 'droid'"), Duration::from_secs(10));
    assert_eq!(text(page, &format!("{toast}.dataset.line")), "0");
    until(page, &format!("{toast}?.dataset.played === 'true'"), Duration::from_secs(20));
    assert_eq!(text(page, "document.getElementById('toast-live').getAttribute('aria-live')"), "polite");
    assert!(text(page, "document.getElementById('toast-live').textContent").as_str().unwrap().starts_with("Droid: "));

    claudia_says_her_lines(page);
    let models = "performance.getEntriesByType('resource').filter((r) => r.name.endsWith('/model.vrm')).length";

    // The arrow keys change the slide. Claudia stays drawn out of sight, so
    // coming back to her is instant.
    let key = |k: &str| {
        format!("document.getElementById('carousel').dispatchEvent(new KeyboardEvent('keydown', {{ key: '{k}', bubbles: true }}))")
    };
    text(page, &key("ArrowRight"));
    assert_eq!(text(page, "document.getElementById('agent-name').textContent"), "Vita");
    until(page, "document.querySelector('#stage .pane[data-agent=claudia]').classList.contains('parked')", Duration::from_secs(5));
    assert_eq!(text(page, "window.fakeCharacter.destroyed"), false, "Claudia is kept");
    assert_eq!(text(page, "document.getElementById('player').src.endsWith('vita/line-1.webm')"), true, "Vita's first line");
    // Vita's model is not installed here, so she cannot be chosen.
    assert_eq!(text(page, "document.getElementById('next').disabled"), true);
    // Shibu, next, is made ready while Vita shows: her model is fetched once.
    until(page, "!!document.querySelector('#stage .pane[data-agent=shibu]')", Duration::from_secs(10));
    text(page, &key("ArrowLeft"));
    assert_eq!(text(page, "document.getElementById('stage').dataset.ready"), "claudia", "Claudia at once");
    text(page, &key("ArrowRight"));
    text(page, &key("ArrowRight"));
    assert_eq!(text(page, "document.getElementById('agent-name').textContent"), "Shibu");
    assert_eq!(text(page, "document.getElementById('agents-live').textContent.startsWith('Shibu, 3 of 5.')"), true);
    // Her model is fetched once: wait for the fetch to finish, then count.
    until(page, &format!("{models} >= 1"), Duration::from_secs(10));
    assert_eq!(text(page, models), 1, "Shibu's model, once");
}

fn choose_shibu(page: &mut Cdp, th: &TestHome, tray: &Tray, model: &Path) {
    // Choose Shibu: her model and voice are saved in the droid's settings.
    assert_eq!(text(page, "document.getElementById('next').textContent"), "Choose Shibu");
    text(page, "document.getElementById('next').click()");
    let chosen = "document.getElementById('agents-live').textContent === 'Shibu is your agent now.'";
    let deadline = Instant::now() + Duration::from_secs(60);
    while page.eval(chosen).unwrap_or(Value::Null) != Value::Bool(true) {
        let error = browser::error_card(page, "#agents-error");
        assert_eq!(error["hidden"], true, "choosing Shibu failed: {error}");
        assert!(Instant::now() < deadline, "Shibu was never chosen");
        std::thread::sleep(POLL);
    }
    let config = first_run::droid_config(&th.home).unwrap();
    assert_eq!(config["vrm"], json!(model.display().to_string()));
    assert_eq!(config["voice_name"], "juniper");
    assert_eq!(config["avatar"], "none", "the rest of the droid's settings are kept");
    // The page closes once the droid has come forward.
    let deadline = Instant::now() + Duration::from_secs(10);
    while !tray.commands.lock().unwrap().contains(&PageCommand::Done) {
        assert!(Instant::now() < deadline, "the page did not close: {:?}", tray.commands.lock().unwrap());
        std::thread::sleep(POLL);
    }
}
