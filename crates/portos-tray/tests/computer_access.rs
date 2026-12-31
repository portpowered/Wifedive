//! The actual settings assets and native command parser. The stand-in CLI
//! reports synthetic app grants and never touches the user's permissions.
#![allow(clippy::unwrap_used)] // Test failures include the browser's actual response.

mod common;

use portos_testkit::{
    TestHome,
    browser::{self, Browser, Cdp},
};
use portos_tray::{
    agents::Agents,
    portos::{Output, Portos},
    settings::{Command, computer},
};
use serde_json::{Value, json};
use std::{
    io,
    sync::Arc,
    time::{Duration, Instant},
};

struct Files(Agents);

impl common::Respond for Files {
    fn respond(&self, stream: std::net::TcpStream) {
        common::answer(stream, &self.0, |_| Value::Null);
    }
}

struct Cli<'a>(&'a [&'a str], Value);

impl Portos for Cli<'_> {
    fn run(&self, args: &[&str]) -> io::Result<Output> {
        assert_eq!(&args[..3], ["--json", "agent", "computer-access"]);
        assert_eq!(&args[3..], self.0);
        Ok(Output { code: 0, stdout: self.1.to_string(), stderr: String::new() })
    }

    fn start_daemon(&self) -> io::Result<()> {
        Err(io::Error::other("no daemon in the test"))
    }
}

fn until(page: &mut Cdp, expression: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while page.eval(expression).ok() != Some(json!(true)) {
        assert!(Instant::now() < deadline, "the page never had {expression}");
    }
}

fn answer(page: &mut Cdp, expected: &[&str], state: &Value) {
    until(page, "access.length === 1");
    let message = page.eval("access.shift()").unwrap();
    let command = Command::parse(&message.to_string()).unwrap();
    assert!(matches!(command, Command::ComputerAccess(_)));
    if let Command::ComputerAccess(action) = command {
        let result = computer::run(&Cli(expected, state.clone()), &action);
        page.eval(&format!("window.portosSettings({result})")).unwrap();
    }
}

#[test]
fn page_cannot_grant_implicitly_or_supply_arbitrary_cli_arguments() {
    for action in ["off", "allow"] {
        let message = json!({"cmd":"computer-access","action":action,"apps":["foo"]});
        assert_eq!(Command::parse(&message.to_string()), None);
    }
    for apps in [json!(["*"]), json!(["--off"]), json!(["chrome.exe", "chrome.exe"]), json!([]), json!("some-app")] {
        let message = json!({"cmd":"computer-access","action":"allow","confirmed":true,"apps":apps});
        assert_eq!(Command::parse(&message.to_string()), None);
    }
}

#[test]
fn computer_access_requires_fresh_consent_for_the_exact_selection() {
    let Some(exe) = browser::find_or_skip("computer_access_requires_fresh_consent_for_the_exact_selection") else { return };
    let home = TestHome::new();
    let server = common::Server::start(Arc::new(Files(Agents::new(None))));
    let browser = Browser::launch(&exe, &home.path().join("profile"), &home.path().join("browser.log"), &[]);
    let mut page = browser.page();
    page.open_with(
        r"
        window.access = [];
        window.ipc = {postMessage: text => { const msg = JSON.parse(text); if(msg.cmd === 'computer-access') access.push(msg); }};
        window.pick = id => document.getElementById('computer-' + id);
        window.extra = text => {pick('extra').value = text; pick('extra').dispatchEvent(new Event('input', {bubbles:true}));};
    ",
        &format!("http://127.0.0.1:{}/settings.html", server.port),
    )
    .unwrap();
    until(&mut page, "typeof portosSettings === 'function'");
    assert_eq!(page.eval("access.length").unwrap(), 0);
    let mut state = json!({"platform":"macos","desktopEnabled":true,"mcpEnabled":false,"bundled":true,"enabled":false,"allowedApps":[]});
    page.eval("pick('access').open = true").unwrap();
    answer(&mut page, &[], &state);
    assert_eq!(page.eval("pick('apps').querySelectorAll('input:checked').length").unwrap(), 0);
    assert_eq!(page.eval("pick('apps').querySelector('input').click(); pick('apply').disabled").unwrap(), true);
    assert_eq!(page.eval("pick('consent').click(); pick('apply').disabled").unwrap(), false);
    assert_eq!(page.eval("extra('*'); pick('consent').checked || !pick('apply').disabled").unwrap(), false);
    assert_eq!(page.eval("extra('com.example.Demo'); pick('apply').click(); access.length").unwrap(), 0);
    page.eval("pick('consent').click(); pick('apply').click(); pick('apply').click()").unwrap();
    state["enabled"] = json!(true);
    state["mcpEnabled"] = json!(true);
    state["mcpInstance"] = json!("computer-use");
    state["allowedApps"] = json!(["com.apple.TextEdit", "com.example.Demo"]);
    state["ready"] = json!(false);
    state["inputPermission"] = json!("denied");
    answer(&mut page, &["--app", "com.apple.TextEdit", "--app", "com.example.Demo"], &state);
    assert_eq!(page.eval("pick('status').textContent.includes('Accessibility')").unwrap(), true);
    assert_eq!(page.eval("pick('advanced').open && pick('extra').value === 'com.example.Demo' && !pick('consent').checked").unwrap(), true);
    assert_eq!(browser::type_scale_problems(&mut page, ""), Vec::<String>::new());
    state["savedMcpEnabled"] = json!(false);
    state["problem"] = json!("MCP desktop control is still on in the daemon.");
    page.eval("pick('refresh').click()").unwrap();
    answer(&mut page, &[], &state);
    assert_eq!(
        page.eval("!pick('off').hidden && pick('picks').disabled && pick('status').textContent.includes('still on')").unwrap(),
        true
    );
    page.eval("pick('off').click()").unwrap();
    state["enabled"] = json!(false);
    state["mcpEnabled"] = json!(false);
    state["problem"] = Value::Null;
    answer(&mut page, &["--off"], &state);
    assert_eq!(page.eval("pick('off').hidden").unwrap(), true);
    state["savedMcpEnabled"] = json!(true);
    state["problem"] = json!("MCP desktop control is off in the daemon but enabled in the saved settings.");
    page.eval("pick('refresh').click()").unwrap();
    answer(&mut page, &[], &state);
    assert_eq!(page.eval("!pick('off').hidden && pick('picks').disabled").unwrap(), true);
    state["savedMcpEnabled"] = json!(false);
    state["problem"] = Value::Null;
    state["desktopEnabled"] = json!(false);
    state["platform"] = json!("windows");
    page.eval("pick('refresh').click()").unwrap();
    answer(&mut page, &[], &state);
    assert_eq!(page.eval("pick('apps').querySelector('input').value").unwrap(), "notepad.exe");
    assert_eq!(page.eval("pick('picks').disabled && pick('apply').disabled").unwrap(), true);
    state["desktopEnabled"] = json!(true);
    state["allowedApps"] = json!(["notepad.exe"]);
    page.eval("pick('refresh').click()").unwrap();
    answer(&mut page, &[], &state);
    page.eval("extra('Code.exe, NOTEPAD.EXE'); pick('consent').click(); pick('apply').click()").unwrap();
    answer(&mut page, &["--app", "notepad.exe", "--app", "code.exe"], &state);
}
