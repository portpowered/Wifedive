use super::*;

#[test]
fn a_new_profile_can_choose_grok_before_any_other_sign_in() {
    let Some(exe) = browser::find_or_skip("a_new_profile_can_choose_grok_before_any_other_sign_in") else { return };
    let th = TestHome::new();
    let server = Server::start(Arc::new(Tray {
        cli: Cli { exe: th.path().join("unused"), home_arg: None, home: th.path().to_owned() },
        home: th.home.clone(),
        agents: Agents::new(None),
        boot: json!({}),
        commands: Mutex::new(vec![]),
        files: vec![],
        state: None,
        opened: Mutex::new(vec![]),
    }));
    let dir = th.path().join("browser");
    let browser = Browser::launch(&exe, &dir.join("profile"), &dir.join("browser.log"), &[]);
    let mut page = browser.page();
    let ipc = r"
        window.commands = [];
        window.ipc = { postMessage: body => window.commands.push(JSON.parse(body)) };
    ";
    let url = format!("http://127.0.0.1:{}/setup.html", server.port);
    page.open_with(ipc, &url).unwrap();
    until(&mut page, "window.commands?.length === 1", Duration::from_secs(30));
    text(&mut page, "window.portosSetup({boot:{stage:'provider'}})");
    assert_eq!(buttons(&mut page, "view-provider"), json!(["Continue with ChatGPT", "Continue with Grok"]));
    assert_eq!(text(&mut page, "window.commands"), json!([{"cmd":"refresh"}]));
    text(&mut page, "document.getElementById('first-grok').click(); document.getElementById('first-chatgpt').click()");
    // The status of the bundled plugin and the droid's profile arrive independently.
    text(&mut page, "window.portosSetup({boot:{stage:'ready'}}); window.portosSetup({wifedive:null})");
    assert_eq!(text(&mut page, "document.getElementById('cloud-step').hidden"), true);
    text(&mut page, "window.portosSetup({standaloneVoice:true,skipCodex:true})");
    assert_eq!(text(&mut page, "document.querySelector('section.on').id"), "view-grok");
    assert_eq!(text(&mut page, "document.getElementById('grok-background').checked"), true);
    assert_eq!(text(&mut page, "window.commands"), json!([{"cmd":"refresh"}, {"cmd":"first-voice","provider":"grok"}]));

    // Reopening setup or launching through the CLI skips the provider chooser.
    let profile = "window.portosSetup({standaloneVoice:true,skipCodex:true})";
    let instance = "window.portosSetup({wifedive:null})";
    for replies in [[instance, profile], [profile, instance]] {
        page.open_with(ipc, &url).unwrap();
        until(&mut page, "window.commands?.length === 1", Duration::from_secs(30));
        text(&mut page, "window.portosSetup({boot:{stage:'ready'}})");
        for reply in replies {
            text(&mut page, reply);
            assert_eq!(text(&mut page, "document.getElementById('cloud-step').hidden"), true);
        }
        assert_eq!(text(&mut page, "document.querySelector('section.on').id"), "view-grok");
        text(&mut page, "document.getElementById('grok-cancel').click()");
        assert_eq!(text(&mut page, "window.commands"), json!([{"cmd":"refresh"}, {"cmd":"done"}]));
    }
}

#[test]
fn the_boot_screen_says_why_port_os_did_not_start_and_retries() {
    let Some(exe) = browser::find_or_skip("the_boot_screen_says_why_port_os_did_not_start_and_retries") else { return };
    let th = TestHome::new();
    // A `portos` that is not there: the start fails at its first step.
    let missing = th.path().join("bin").join(format!("portos{}", std::env::consts::EXE_SUFFIX));
    let cli = Cli { exe: missing, home_arg: Some(th.path().to_owned()), home: th.path().to_owned() };
    let mut stages = vec![];
    let report = tray::ensure_with(&cli, POLL, &mut |stage| stages.push(stage.as_str()));
    assert_eq!(stages, ["daemon"]);
    let boot = page::started(&report);
    assert_eq!(boot["boot"]["stage"], "failed");
    assert_eq!(boot["boot"]["reason"], "PORTOS_FAILED");

    let tray = Arc::new(Tray {
        cli,
        home: th.home.clone(),
        agents: Agents::new(None),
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
    page.open_with(IPC, &format!("http://127.0.0.1:{}/setup.html?view=boot", server.port)).unwrap();

    assert_failed_start(&mut page);

    assert_other_start_errors(&mut page);

    assert_start_retry(&mut page, &tray);

    drop(page);
    drop(browser);
    drop(server);
}

fn assert_failed_start(page: &mut Cdp) {
    // The first step failed, plainly: the error card, with a title, what
    // happened and what to do in one paragraph of plain words, and at the
    // bottom the code, small, the start's own words under Details, and Try
    // again at the right. No x: the start cannot be dismissed.
    until(page, "!document.getElementById('boot-error').hidden", Duration::from_secs(30));
    // The window is the header, the stepper and the error card: no second
    // logo, subtitle or heading. A screen reader hears what they said.
    has_one_header(page, "Port OS Wifedive", "the boot screen, failed");
    let live = "document.getElementById('boot-live')";
    assert_eq!(text(page, &format!("{live}.getAttribute('aria-live')")), "polite");
    assert_eq!(text(page, &format!("{live}.textContent")), "Port OS Wifedive did not start. Couldn't start Port OS Wifedive");
    let card = browser::error_card(page, "#boot-error");
    assert_eq!(card["role"], "alert", "{card}");
    assert_eq!(card["heading"], "H3", "{card}");
    assert_eq!(card["title"], "Couldn't start Port OS Wifedive", "{card}");
    assert_eq!(card["code"], "PORTOS_FAILED", "{card}");
    let caption = text(page, "parseFloat(getComputedStyle(document.documentElement).getPropertyValue('--type-caption-size'))");
    assert_eq!((&card["code_size"], &card["code_below"]), (&caption, &json!(true)), "the code, small, at the bottom left: {card}");
    assert_eq!(card["paragraphs"], 1, "what happened and what to do, one paragraph: {card}");
    assert_eq!(card["dismiss"], Value::Null, "{card}");
    assert_eq!(card["what"], "Port OS Wifedive couldn't run its own program (portos).", "{card}");
    assert_eq!(card["fix"], "Try again. If it keeps failing, run portos doctor to see what's wrong.", "{card}");
    assert!(card["detail"].as_str().unwrap().contains("cannot run"), "{card}");
    assert_eq!(card["actions"], json!(["Try again"]), "{card}");
    assert_eq!((&card["last"], &card["right_gap"]), (&json!(true), &json!(0)), "Try again, at the bottom right: {card}");
    assert_eq!(card["details_open"], false, "Details, closed: {card}");
    // Details opens the start's own words, and closes them.
    text(page, "document.querySelector('#boot-error .error-card-more').click()");
    assert_eq!(browser::error_card(page, "#boot-error")["details_open"], true);
    text(page, "document.querySelector('#boot-error .error-card-more').click()");
    assert_eq!(browser::error_card(page, "#boot-error")["details_open"], false);
    let steps = text(page, "[...document.querySelectorAll('#boot-steps li')].filter((li) => !li.hidden).map((li) => li.className)");
    assert_eq!(steps, json!(["failed", "", ""]));
    keeps_to_the_type_scale(page, "the boot screen, failed");
    // Try again is a button the keyboard reaches.
    text(page, "document.getElementById('boot-retry').focus()");
    assert_eq!(text(page, "document.activeElement.id"), "boot-retry");
}

fn assert_other_start_errors(page: &mut Cdp) {
    // The droid's plugin missing from the installation: what that means and
    // what to do, not the command's words (those are under Details).
    let missing = "`portos agent setup` failed: the agent plugin is not bundled with this portos; pass --from <plugin dir>";
    let failed = json!({"boot": {"stage": "failed", "reason": "DROID_SETUP_FAILED", "message": missing}});
    text(page, &format!("window.portosSetup({failed})"));
    let card = browser::error_card(page, "#boot-error");
    assert_eq!(card["title"], "Couldn't set up the droid", "{card}");
    assert_eq!(card["code"], "DROID_SETUP_FAILED", "{card}");
    assert_eq!(card["what"], "Port OS Wifedive couldn't find the droid's plugin that comes with it.", "{card}");
    assert_eq!(card["fix"], "Reinstall Port OS Wifedive, then try again.", "{card}");
    assert_eq!(card["detail"], missing, "{card}");
    assert_eq!(card["right_gap"], 0, "{card}");
    keeps_to_the_type_scale(page, "the boot screen, the droid not set up");
    browser::screenshot(page, "error-card-setup-droid-setup-failed", Some((520, 720)));
    // A code the page does not know: Error, the code, and the generic advice.
    let odd = json!({"boot": {"stage": "failed", "reason": "SOMETHING_NEW", "message": "a new kind of failure"}});
    text(page, &format!("window.portosSetup({odd})"));
    let card = browser::error_card(page, "#boot-error");
    assert_eq!(card["title"], "Error", "{card}");
    assert_eq!(card["code"], "SOMETHING_NEW", "{card}");
    assert_eq!(card["what"], "Something went wrong.", "{card}");
    assert_eq!(card["fix"], "Try again. If it keeps failing, run portos doctor or check logs\\daemon.log in the Port OS home.", "{card}");
    assert_eq!(card["detail"], "a new kind of failure", "{card}");
    keeps_to_the_type_scale(page, "the boot screen, an unknown code");
    browser::screenshot(page, "error-card-setup-unknown-code", Some((520, 720)));
}

fn assert_start_retry(page: &mut Cdp, tray: &Tray) {
    let live = "document.getElementById('boot-live')";
    // Try again: the page goes back to the first step and asks the tray.
    text(page, "document.getElementById('boot-retry').click()");
    assert_eq!(text(page, "document.getElementById('boot-error').hidden"), true);
    let steps = text(page, "[...document.querySelectorAll('#boot-steps li')].filter((li) => !li.hidden).map((li) => li.className)");
    assert_eq!(steps, json!(["active", "", ""]));
    assert_eq!(text(page, &format!("{live}.textContent")), "Starting Port OS Wifedive...");
    has_one_header(page, "Port OS Wifedive", "the boot screen, starting");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !tray.commands.lock().unwrap().contains(&PageCommand::Retry) {
        assert!(Instant::now() < deadline, "the page did not ask to retry");
        std::thread::sleep(POLL);
    }

    // The tray pushes each step, then ready.
    for (state, classes, said) in [
        (page::starting(tray::Stage::Droid), json!(["done", "active", ""]), "Setting up your agent..."),
        (json!({"boot": {"stage": "ready"}}), json!(["done", "done", "done"]), "Port OS Wifedive is ready."),
    ] {
        text(page, &format!("window.portosSetup({state})"));
        let steps = text(page, "[...document.querySelectorAll('#boot-steps li')].filter((li) => !li.hidden).map((li) => li.className)");
        assert_eq!(steps, classes, "{state}");
        assert_eq!(text(page, &format!("{live}.textContent")), said, "{state}");
    }
    has_one_header(page, "Port OS Wifedive", "the boot screen, ready");
    keeps_to_the_type_scale(page, "the boot screen, ready");
}
