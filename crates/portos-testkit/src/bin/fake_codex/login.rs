use std::io::Write;
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::send;

/// With `fake-login-pending`, expose the code and wait for the test to complete sign-in.
pub(super) fn start(home: &Path, id: Value, attempt: u32, out: &mut impl Write) {
    let login = format!("login-{attempt}");
    let code = if attempt == 1 { "FAKE-CODE".to_owned() } else { format!("FAKE-{attempt}") };
    let reply = json!({"id": id, "result": {"type": "chatgptDeviceCode", "loginId": login,
        "verificationUrl": "https://auth.example.test/device", "userCode": code}});
    let early = home.join("fake-login-early").exists();
    if !early {
        send(out, &reply);
    }
    let marker = home.join("fake-login-pending");
    let deadline = Instant::now() + Duration::from_secs(30);
    while marker.exists() && Instant::now() < deadline {
        // Consume one failure per attempt. The next code remains pending until released.
        for reason in ["cancelled", "expired"] {
            if std::fs::remove_file(home.join(format!("fake-login-{reason}"))).is_ok() {
                send(
                    out,
                    &json!({"method": "account/login/completed",
                    "params": {"loginId": login, "success": false, "error": reason}}),
                );
                return;
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let success = !marker.exists() && portos_testkit::write_fake_codex_auth(&home.join("auth.json")).is_ok();
    if success {
        let _ = std::fs::remove_file(home.join("fake-signed-out"));
    }
    send(out, &json!({"method": "account/login/completed", "params": {"loginId": login, "success": success}}));
    if early {
        send(out, &reply);
    }
}
