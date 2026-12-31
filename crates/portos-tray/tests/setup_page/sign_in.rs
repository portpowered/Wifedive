use portos_testkit::FakeTokenService;

use super::*;

/// Starts the daemon for `th` as the tray does, and waits until it answers.
fn start_daemon(cli: &Cli, th: &TestHome) {
    use portos_tray::portos::Portos as _;
    cli.start_daemon().unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let o = run(th.path(), &["--no-ephemeral", "--json", "status"]);
        if o.status.success() && serde_json::from_slice::<Value>(&o.stdout).is_ok_and(|v| v["starting"] == false) {
            return;
        }
        assert!(Instant::now() < deadline, "the daemon did not start: {}", String::from_utf8_lossy(&o.stderr));
        std::thread::sleep(POLL);
    }
}

/// Clicks the button `id`.
fn click(page: &mut Cdp, id: &str) {
    text(page, &format!("document.getElementById('{id}').click()"));
}

/// The stepper: each step's label and class.
fn stepper(page: &mut Cdp) -> Value {
    text(
        page,
        "[...document.querySelectorAll('#boot-steps li')].filter((li) => !li.hidden).map((li) => [li.textContent.trim(), li.className])",
    )
}

/// Holds the first cloud status reply until the test releases it.
const PAUSE_CLOUD_STATUS: &str = r"
if (new URLSearchParams(location.search).has('pause-cloud-status')) {
  const fetchNow = window.fetch;
  const initialStatus = new Promise((resolve) => { window.releaseCloudStatus = resolve; });
  window.fetch = (url, options) => {
    const response = fetchNow(url, options);
    return url === '/ipc' && JSON.parse(options.body).cmd === 'cloud' ? initialStatus.then(() => response) : response;
  };
}
";

/// Sign in to Port OS, against a real daemon and a loopback token service
/// (never Port OS Cloud): the step comes after Port OS has started and is
/// required; Sign in opens the daemon's sign-in page (the page names no
/// address) and shows the code small; the window goes on by itself once
/// the daemon has the link; already linked is done; a declined, expired or
/// unreachable sign-in is the error card with Try again, and no way around.
#[test]
fn sign_in_to_port_os_opens_the_sign_in_page_and_goes_on_once_linked() {
    let Some(exe) = browser::find_or_skip("sign_in_to_port_os_opens_the_sign_in_page_and_goes_on_once_linked") else { return };
    let th = TestHome::new();
    let service = FakeTokenService::start();
    service.configure(&th);
    service.set_device_code_error(Some("authorization_pending"));
    let cli = Cli { exe: workspace_bin("portos"), home_arg: Some(th.path().to_owned()), home: th.path().to_owned() };
    let _stop = StopDaemon(&th);
    start_daemon(&cli, &th);

    // Port OS has started; the droid is still being set up.
    let tray = Arc::new(Tray {
        cli: cli.clone(),
        home: th.home.clone(),
        agents: Agents::new(None),
        boot: json!({}),
        commands: Mutex::new(vec![]),
        files: vec![],
        state: Some(json!({"boot": {"stage": "droid"}, "standaloneVoice": false})),
        opened: Mutex::new(vec![]),
    });
    let server = Server::start(tray.clone());
    let dir = th.path().join("browser");
    let browser = Browser::launch(&exe, &dir.join("profile"), &dir.join("browser.log"), &[]);
    let mut page = browser.page();
    let url = format!("http://127.0.0.1:{}/setup.html?view=setup", server.port);
    page.open_with(&[PAUSE_CLOUD_STATUS, IPC].join("\n"), &format!("{url}&pause-cloud-status")).unwrap();

    initial_sign_in(&mut page, &tray);
    pending_sign_in(&mut page, &tray, &service);

    // Required: the droid is ready, but the setup waits for the sign-in.
    text(&mut page, "window.portosSetup({boot: {stage: 'ready'}})");
    assert_eq!(text(&mut page, "document.getElementById('view-boot').classList.contains('on')"), true);
    assert_eq!(stepper(&mut page)[1], json!(["Sign in to Port OS", "active"]));

    // Approved on the website: the daemon stores the link and the window
    // goes on to the agent by itself.
    service.set_device_code_error(None);
    until(&mut page, "document.getElementById('view-agents').classList.contains('on')", Duration::from_secs(30));
    assert_eq!(text(&mut page, "document.getElementById('title').textContent"), "Set up Port OS Wifedive");
    assert_eq!(serde_json::from_slice::<Value>(&run(th.path(), &["--json", "cloud", "status"]).stdout).unwrap()["linked"], true);

    // Already linked: the step is done (the droid is being set up again
    // here), and Sign in is signed in too.
    page.open_with(IPC, &url).unwrap();
    until(&mut page, "document.querySelector('#boot-steps li[data-stage=\"cloud\"]').className === 'done'", Duration::from_secs(30));
    assert_eq!(stepper(&mut page)[2], json!(["Setting up your agent", "active"]));
    assert_eq!(text(&mut page, "document.getElementById('cloud-step').hidden"), true);
    assert_eq!(cloud::link(&cli).state, json!({"cloud": {"state": "linked", "connection": "disabled"}}), "ALREADY_LINKED");
    assert_eq!(tray.opened.lock().unwrap().len(), 1, "nothing more was opened");

    sign_in_errors(&mut page, &url, &th, service);
    assert_eq!(tray.opened.lock().unwrap().len(), 3, "each started sign-in opened its page once");
}

fn initial_sign_in(page: &mut Cdp, tray: &Tray) {
    // The step, after Starting Port OS: one line and Sign in. No skip.
    until(page, "!document.getElementById('cloud-step').hidden", Duration::from_secs(30));
    assert_eq!(text(page, "document.getElementById('cloud-sign-in').disabled"), true);
    text(page, "window.releaseCloudStatus(); true");
    until_sign_in_ready(page);
    assert!(tray.commands.lock().unwrap().contains(&PageCommand::Cloud), "the page asks for the sign-in's state");
    has_one_header(page, "Port OS Wifedive", "the sign-in step");
    assert_eq!(
        stepper(page),
        json!([["Starting Port OS Wifedive", "done"], ["Sign in to Port OS", "active"], ["Setting up your agent", ""], ["Ready", ""]])
    );
    assert_eq!(buttons(page, "cloud-step"), json!(["Sign in"]));
    assert_eq!(text(page, "document.getElementById('boot-live').textContent"), "Sign in to Port OS...");
    keeps_to_the_type_scale(page, "the sign-in step");
    browser::screenshot(page, "setup-signin", Some((520, 720)));
}

fn pending_sign_in(page: &mut Cdp, tray: &Tray, service: &FakeTokenService) {
    // Sign in: the tray opens the daemon's sign-in page (in the real tray
    // only if it is https://; the loopback token service's is http), and
    // the window says to finish in the browser, with the code small.
    click(page, "cloud-sign-in");
    until(page, "document.getElementById('cloud-code').textContent === 'TEST-CODE'", Duration::from_secs(30));
    assert_eq!(tray.opened.lock().unwrap().as_slice(), [format!("{}/device", service.url())]);
    assert_eq!(
        text(page, "document.getElementById('cloud-text').textContent"),
        "Finish signing in in your browser. This window goes on by itself."
    );
    let page_text = service.url().trim_start_matches("http://").to_owned() + "/device";
    assert_eq!(text(page, "document.getElementById('cloud-page').textContent"), page_text.as_str());
    assert_eq!(buttons(page, "cloud-step"), json!(["Open the sign-in page again", "Copy"]));
    assert_eq!(text(page, "document.getElementById('boot-live').textContent"), "Sign in to Port OS: finish signing in in your browser.");
    keeps_to_the_type_scale(page, "the sign-in step, waiting");
    browser::screenshot(page, "setup-signin-waiting", Some((520, 720)));
}

fn sign_in_errors(page: &mut Cdp, url: &str, th: &TestHome, service: FakeTokenService) {
    // A sign-in that took too long, then one declined: the error card, with
    // Try again alone.
    assert!(run(th.path(), &["cloud", "unlink"]).status.success());
    service.set_device_code_error(Some("expired_token"));
    page.open_with(IPC, url).unwrap();
    until_sign_in_ready(page);
    click(page, "cloud-sign-in");
    until(page, "!document.getElementById('cloud-error').hidden", Duration::from_secs(30));
    let card = browser::error_card(page, "#cloud-error");
    assert_eq!((card["title"].clone(), card["code"].clone()), (json!("The sign-in took too long"), json!("LINK_EXPIRED")), "{card}");
    assert_eq!(buttons(page, "cloud-error"), json!(["Details", "Try again"]), "no skip");
    assert_eq!(text(page, "document.getElementById('cloud-step').hidden"), true);
    assert_eq!(stepper(page)[1], json!(["Sign in to Port OS", "failed"]));
    assert_eq!(text(page, "document.getElementById('boot-live').textContent"), "Sign in to Port OS: The sign-in took too long");
    service.set_device_code_error(Some("access_denied"));
    click(page, "cloud-retry");
    until(page, "document.querySelector('#cloud-error .error-card-code code')?.textContent === 'LINK_DENIED'", Duration::from_secs(30));
    assert_eq!(browser::error_card(page, "#cloud-error")["title"], "Sign-in was declined");

    // Port OS Cloud does not answer: the error card says to check the
    // network, with Try again.
    drop(service);
    click(page, "cloud-retry");
    until(
        page,
        "document.querySelector('#cloud-error .error-card-code code')?.textContent === 'CLOUD_UNREACHABLE'",
        Duration::from_secs(30),
    );
    assert_eq!(browser::error_card(page, "#cloud-error")["title"], "Couldn't reach Port OS");
    keeps_to_the_type_scale(page, "the sign-in step, failed");
    browser::screenshot(page, "setup-signin-error", Some((520, 720)));
}

fn until_sign_in_ready(page: &mut Cdp) {
    until(
        page,
        "!document.getElementById('cloud-step').hidden && !document.getElementById('cloud-sign-in').disabled",
        Duration::from_secs(30),
    );
}
