use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use portos_testkit::TestHome;
use portos_tray::portos::{self, Output};
use serde_json::json;

use super::*;

struct Late {
    ready: Arc<AtomicBool>,
    attempts: Arc<Mutex<Vec<i32>>>,
    refusals: AtomicUsize,
}

impl Portos for Late {
    fn run(&self, args: &[&str]) -> std::io::Result<Output> {
        let state = match args {
            ["--no-ephemeral", "--json", "status"] => json!({"starting": false}),
            ["--no-ephemeral", "--json", "instances", "list"] => {
                json!({"instances": [{"id": portos::INSTANCE, "status": "ready"}]})
            }
            ["--json", "wifedive", "analytics", "record", event] => {
                assert_eq!(serde_json::from_str::<serde_json::Value>(event).unwrap(), json!({"event": "wd_install"}));
                assert!(self.ready.load(Ordering::Acquire), "the tray received readiness before recording");
                let code = i32::from(self.refusals.try_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1)).is_ok());
                self.attempts.lock().unwrap().push(code);
                return Ok(Output { code, stdout: r#"{"recorded":true}"#.into(), stderr: String::new() });
            }
            _ => panic!("unexpected startup command"),
        };
        Ok(Output { code: 0, stdout: state.to_string(), stderr: String::new() })
    }

    fn start_daemon(&self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn the_install_ping_goes_once_the_instance_is_ready_with_no_restart() {
    let th = TestHome::new();
    let ready = Arc::new(AtomicBool::new(false));
    let attempts = Arc::new(Mutex::new(vec![]));
    let worker = || Late { ready: ready.clone(), attempts: attempts.clone(), refusals: AtomicUsize::new(2) };
    let (events, received) = std::sync::mpsc::sync_channel(4);
    let sent_ready = ready.clone();
    let mut waits = 0;
    let file = th.home.instances_dir().join("wifedive.toml");
    let no_bundle = || Ok(Output { stdout: r#"{"configured":false}"#.into(), ..Output::default() });
    spawn_startup(
        worker(),
        th.home.clone(),
        no_bundle,
        move |event| {
            if matches!(event, User::Ready(_)) {
                sent_ready.store(true, Ordering::Release);
            }
            events.try_send(event).unwrap();
        },
        move || {
            waits += 1;
            if waits == 1 {
                std::fs::write(&file, "[instance]\nid = \"wifedive\"\n").unwrap();
            }
            waits < 10
        },
    )
    .join()
    .unwrap();
    let events: Vec<_> = received.try_iter().collect();
    assert!(matches!(events.as_slice(), [User::Stage(Stage::Daemon), User::Stage(Stage::Droid), User::Ready(report)]
        if report.problem.is_none() && report.droid_status.as_deref() == Some("ready")));
    assert_eq!(*attempts.lock().unwrap(), [1, 1, 0]);
    spawn_startup(worker(), th.home.clone(), no_bundle, |_| {}, || panic!("nothing owed")).join().unwrap();
    assert_eq!(*attempts.lock().unwrap(), [1, 1, 0], "exactly one ping was accepted");
}
