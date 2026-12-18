//! Send the fake registrar's real report through the page route and the worker.

use std::io::{Read, Write};

use portos_agent::avatar::{AvatarRequest, AvatarServer};
use portos_agent::hotkey::{Hotkey, HotkeyError, HotkeyRegistrar, Target, registration_report};
use tokio::sync::mpsc;

use super::{common::wifedive, *};

#[derive(Default)]
struct Registrar {
    next: Option<HotkeyError>,
}

impl HotkeyRegistrar for Registrar {
    type Lease = ();

    fn probe(&self, _: [u8; 2]) -> Result<(), HotkeyError> {
        Ok(())
    }

    fn register(&self, _: Target, _: impl Fn([u32; 2]) + 'static) -> Result<(), HotkeyError> {
        self.next.map_or(Ok(()), Err)
    }
}

fn relay_report(avatar: &AvatarServer, body: Value) {
    let host = format!("127.0.0.1:{}", avatar.port());
    let mut stream = TcpStream::connect(&host).unwrap();
    stream.set_read_timeout(Some(WAIT)).unwrap();
    let body = body.to_string();
    write!(stream, "POST /v1/hotkey?t={} HTTP/1.1\r\nHost: {host}\r\nContent-Length: {}\r\n\r\n{body}", avatar.token(), body.len())
        .unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    assert!(reply.starts_with("HTTP/1.1 204"));
}

#[test]
fn the_fake_registrars_outcomes_reach_worker_status_and_settings() {
    let th = TestHome::new();
    install(&th, "portos-skydive", "portos-skydive-worker", WIFEDIVE);
    let file = th.home.instances_dir().join("wifedive.toml");
    std::fs::write(file, format!("{WIFEDIVE}hotkey = \"ctrl+alt+w\"\nanalytics = false\n")).unwrap();
    let _daemon = wifedive::start_daemon(th.path(), None);
    let initial = wifedive::status(th.path());
    let worker = u32::try_from(initial["hotkeyWorker"].as_u64().unwrap()).unwrap();
    let binding = serde_json::from_value(initial["hotkeyChord"].clone()).unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    let (tx, mut rx) = mpsc::channel(4);
    let avatar = runtime.block_on(AvatarServer::start(0, None, None, None, tx)).unwrap();
    assert_eq!(settings::hotkey_status(&wifedive::cli(&th), &th.home)["hotkeyActivation"]["hotkeyState"], "pending");

    for (error, state, kind, reason) in [
        (None, "registered", None, None),
        (Some(HotkeyError { code: 1409, conflict: true }), "taken", Some("CONFLICT"), Some("HOTKEY_IN_USE")),
        (Some(HotkeyError { code: 5, conflict: false }), "native_failure", Some("UNAVAILABLE"), Some("HOTKEY_REGISTRATION_FAILED")),
    ] {
        let registrar = Registrar { next: error };
        registrar.probe(binding).unwrap();
        let target = (worker, binding);
        let mut hotkey = Hotkey::new(registrar);
        let result = hotkey.follow(Some(target), |_| {}).unwrap();
        relay_report(&avatar, registration_report(target, result));
        let request = runtime.block_on(async { tokio::time::timeout(WAIT, rx.recv()).await }).unwrap();
        let Some(AvatarRequest::Hotkey(mut report)) = request else { panic!("missing registration report") };
        report.insert("avatar".to_owned(), json!(std::process::id()));
        let body = json!({"hotkey_report": report}).to_string();
        let reply =
            run(th.path(), &["--no-ephemeral", "--json", "devices", "control", "wifedive", "wifedive", "get-status", "--body", &body]);
        assert!(reply.status.success());
        let status = wifedive::status(th.path());
        assert_eq!(status["hotkeyRegistered"], error.is_none());
        assert_eq!(status["hotkeyRegistration"], state);
        let activation = &settings::hotkey_status(&wifedive::cli(&th), &th.home)["hotkeyActivation"];
        assert_eq!(activation["hotkeyState"], state);
        assert_eq!(activation["hotkeyError"], status["hotkeyError"]);
        let data = &activation["hotkeyError"]["data"];
        assert_eq!(data["type"].as_str(), kind);
        assert_eq!(data["reason"].as_str(), reason);
        assert_eq!(data["nativeCode"], json!(error.map(|error| error.code)));
    }
}
