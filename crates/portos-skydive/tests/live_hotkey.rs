//! H8. Owner only. A real avatar receives Ctrl+Alt+W on Windows. The
//! call uses `FakeSkydive`, its fake sign-in, a still picture and a fake sink.
#![cfg(all(windows, debug_assertions))]
#![allow(clippy::unwrap_used)] // Fixture setup and input failures must fail this owner-run test.

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use portos_testkit::skydive::{FakeSkydive, Script};
use portos_testkit::{TestHome, workspace_bin};
use portos_windows_desktop::{key_down, key_up, send};
use serde_json::Value;

fn portos(th: &TestHome) -> Command {
    let mut cmd = Command::new(workspace_bin("portos"));
    cmd.arg("--home").arg(th.path()).stdin(Stdio::null()).stderr(Stdio::null()).stdout(Stdio::null());
    cmd
}

struct Daemon<'a>(&'a TestHome, Child);

impl Drop for Daemon<'_> {
    fn drop(&mut self) {
        let _ = portos(self.0).arg("stop").status();
        let deadline = Instant::now() + Duration::from_secs(20);
        while matches!(self.1.try_wait(), Ok(None)) && Instant::now() < deadline {
            std::thread::yield_now();
        }
        let _ = self.1.kill();
        let _ = self.1.wait();
    }
}

fn install(th: &TestHome, fake: &FakeSkydive) {
    th.install_wifedive(&workspace_bin("portos-skydive-worker"), &fake.endpoint());
    let config = th.home.instances_dir().join("wifedive.toml");
    let mut body = std::fs::read_to_string(&config).unwrap();
    body.push_str("hotkey = true\nanalytics = false\n");
    std::fs::write(config, body).unwrap();

    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../portos-agent/plugin");
    let dir = th.home.plugin_dir("agent", "0.1.0");
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    for name in ["plugin.toml", "config.schema.json"] {
        std::fs::copy(src.join(name), dir.join(name)).unwrap();
    }
    for name in ["portos-agent-worker", "portos-avatar"] {
        std::fs::copy(workspace_bin(name), dir.join("bin").join(format!("{name}.exe"))).unwrap();
    }
    let exe = workspace_bin("portos");
    let body = format!(
        "schema_version = 1\n[instance]\nid = \"agent\"\nplugin = \"agent\"\nversion = \"0.1.0\"\n[config]\n\
        voice = \"wifedive\"\nwake_engine = \"off\"\navatar = \"window\"\nportos_path = '{}'\n",
        exe.display()
    );
    std::fs::write(th.home.instances_dir().join("agent.toml"), body).unwrap();
}

fn until(th: &TestHome, state: &str, stopped: bool) {
    let end = Instant::now() + Duration::from_secs(45);
    loop {
        let out = portos(th).args(["--no-ephemeral", "--json", "wifedive", "status"]).stdout(Stdio::piped()).output().unwrap();
        let status = serde_json::from_slice::<Value>(&out.stdout).unwrap_or_default();
        assert!(status["hotkeyError"].is_null(), "shortcut unavailable");
        if status["hotkeyRegistered"] == true && status["callState"] == state && (!stopped || status["reason"] == "user_stop") {
            return;
        }
        assert!(Instant::now() < end, "timed out waiting for the avatar and call state");
        std::thread::yield_now();
    }
}

fn press() {
    let (ctrl, alt, w) = (0x11, 0x12, u16::from(b'W'));
    send(&[key_down(ctrl, false), key_down(alt, false), key_down(w, false), key_up(w, false), key_up(alt, false), key_up(ctrl, false)])
        .unwrap();
}

#[test]
#[ignore = "owner only: opens the real avatar and sends Ctrl+Alt+W twice"]
fn live_hotkey_starts_and_ends_a_fake_call() {
    if std::env::var("PORTOS_SKYDIVE_LIVE").as_deref() != Ok("1") || std::env::var("PORTOS_SKYDIVE_DESKTOP").as_deref() != Ok("1") {
        return;
    }
    let th = TestHome::new();
    let fake = FakeSkydive::start(Script::input_text());
    install(&th, &fake);
    let _daemon = Daemon(&th, portos(&th).arg("daemon").spawn().unwrap());
    until(&th, "idle", false);
    press();
    until(&th, "open", false);
    press();
    until(&th, "idle", true);
    assert!(!fake.received().iter().any(|m| m["type"] == "input.text.append"));
}
