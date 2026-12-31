//! The actual Usage assets with a stand-in for the window's native IPC.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use portos_testkit::browser::{self, Browser};
use portos_tray::agents::Agents;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::{Duration, Instant};

struct Files(Agents);

impl common::Respond for Files {
    fn respond(&self, stream: std::net::TcpStream) {
        common::answer(stream, &self.0, |_| Value::Null);
    }
}

const IPC: &str = r"
window.actions = [];
window.ipc = {postMessage: cmd => actions.push(cmd)};
window.setInterval = (f, ms) => { window.poll = f; window.delay = ms; };
Date.now = () => 1800000000000;
";

#[test]
fn usage_shows_bars_reset_times_live_limits_and_sign_in() {
    let Some(exe) = browser::find_or_skip("usage_shows_bars_reset_times_live_limits_and_sign_in") else { return };
    let temp = tempfile::tempdir().unwrap();
    let server = common::Server::start(Arc::new(Files(Agents::new(None))));
    let browser = Browser::launch(&exe, &temp.path().join("profile"), &temp.path().join("browser.log"), &[]);
    let mut page = browser.page();
    page.open_with(IPC, &format!("http://127.0.0.1:{}/usage.html", server.port)).unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while page.eval("typeof portosUsage === 'function'").ok() != Some(Value::Bool(true)) {
        assert!(Instant::now() < deadline, "the usage page did not load");
    }
    let state = json!({
        "primary":{"usedPercent":23,"windowDurationMins":300,"resetsAt":1_800_008_040},
        "secondary":{"usedPercent":75,"windowDurationMins":10080,"resetsAt":1_800_200_000},
        "credits":{"balance":12.345,"hasCredits":true}
    });
    page.eval(&format!("window.plan={state}; portosUsage(plan); true")).unwrap();
    let text = page.eval("document.body.innerText").unwrap();
    let text = text.as_str().unwrap();
    for part in ["Plan usage", "5-hour", "23% used", "Resets in 2 h 14 min", "Weekly", "75% used", "Resets at", "Credits"] {
        assert!(text.contains(part), "missing {part}");
    }
    assert_eq!(page.eval("[...document.querySelectorAll('progress')].map(p=>p.value)").unwrap(), json!([23, 75]));
    assert_eq!(
        page.eval("document.querySelector('#balance').textContent").unwrap(),
        page.eval("new Intl.NumberFormat(undefined,{maximumFractionDigits:2}).format(12.345)").unwrap()
    );
    assert_eq!(page.eval("document.querySelector('#limit').hidden").unwrap(), true);
    assert_eq!(browser::type_scale_problems(&mut page, ""), Vec::<String>::new());
    page.eval(
        "plan.secondary.usedPercent=100; plan.limitReached=true; plan.credits={hasCredits:false, overageLimitReached:true};
        plan.spendControlReached=true; portosUsage(plan); true",
    )
    .unwrap();
    let body = page.eval("document.body.innerText").unwrap();
    for part in ["100% used", "You've reached your limit; it resets at", "Credits are exhausted", "Overage limit", "Spend control"] {
        assert!(body.as_str().unwrap().contains(part), "missing {part}");
    }
    assert_eq!(
        page.eval("plan.primary={usedPercent:100}; portosUsage(plan); document.querySelector('#limit').textContent").unwrap(),
        "You've reached your limit."
    );
    assert_eq!(page.eval("portosUsage({credits:{unlimited:true}}); document.querySelector('#balance').textContent").unwrap(), "Unlimited");
    assert_eq!(page.eval("document.querySelectorAll('progress').length").unwrap(), 0);
    assert_eq!(page.eval("portosUsage(null); document.querySelector('.error-card').hidden").unwrap(), false);
    assert_eq!(page.eval("actions[0]").unwrap(), "load");
    assert_eq!(page.eval("delay").unwrap(), 60000);
    let commands = page
        .eval("actions.length=0; document.querySelector('#sign-in').click(); dispatchEvent(new Event('focus')); poll(); actions")
        .unwrap();
    assert_eq!(commands, json!(["sign-in", "load", "load"]));

    // A profile change replaces even a visible ChatGPT sign-in card. Only
    // voice is metered locally, and an unreadable counter is not zero usage.
    let grok = json!({"provider":"grok", "voice":true, "grokVoiceUsage":{"connectedMillis":90000,"calls":2}});
    let body = page.eval(&format!("window.grokUsage={grok}; portosUsage(grokUsage); document.body.innerText")).unwrap();
    let text = body.as_str().unwrap();
    for part in ["Grok Voice", "This month (UTC)", "Connected time", "Calls", "local estimate", "xAI"] {
        assert!(text.contains(part), "missing {part} in {text}");
    }
    for part in ["ChatGPT", "Sign in", "Codex", "Credits", "Plan usage"] {
        assert!(!text.contains(part), "unexpected {part} in {text}");
    }
    assert_eq!(
        page.eval("document.querySelector('#grok-time').textContent").unwrap(),
        page.eval("(1.5).toLocaleString() + ' min'").unwrap()
    );
    assert_eq!(page.eval("document.querySelector('#grok-calls').textContent").unwrap(), page.eval("(2).toLocaleString()").unwrap());
    assert_eq!(browser::type_scale_problems(&mut page, ""), Vec::<String>::new());
    let body = page.eval("grokUsage.grokVoiceUsage=null; portosUsage(grokUsage); document.body.innerText").unwrap();
    let text = body.as_str().unwrap();
    assert!(text.contains("estimate is unavailable") && !text.contains("Connected time") && !text.contains("Sign in"), "{text}");
    let body = page.eval("grokUsage.voice=false; portosUsage(grokUsage); document.body.innerText").unwrap();
    let text = body.as_str().unwrap();
    assert!(text.contains("Grok tasks") && text.contains("task usage") && !text.contains("unavailable") && !text.contains("Sign in"));
    let body = page.eval("portosUsage(plan); document.body.innerText").unwrap();
    let text = body.as_str().unwrap();
    assert!(text.contains("Plan usage") && !text.contains("Grok"), "{text}");
}
