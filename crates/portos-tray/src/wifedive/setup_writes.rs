use std::cell::Cell;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::time::Duration;

use portos_testkit::TestHome;

use super::*;
use crate::portos::Output;

const WAIT: Duration = Duration::from_secs(5);

thread_local! {
    static WAITING: Cell<Option<SyncSender<()>>> = const { Cell::new(None) };
}

pub(super) fn at_writer() {
    if let Some(waiting) = WAITING.take() {
        assert!(matches!(CONFIG_WRITER.try_lock(), Err(std::sync::TryLockError::WouldBlock)));
        waiting.send(()).unwrap();
    }
}

struct Writer<'a> {
    home: &'a Home,
    pause: Option<(SyncSender<()>, Receiver<()>)>,
}

impl Portos for Writer<'_> {
    fn run(&self, args: &[&str]) -> std::io::Result<Output> {
        if let ["--json", "instances", "update", INSTANCE, "--set", patch] = args {
            if let Some((entered, finish)) = &self.pause {
                entered.send(()).unwrap();
                finish.recv_timeout(WAIT).unwrap();
            }
            let mut settings = config(self.home).unwrap();
            let patch: Map<String, Value> = serde_json::from_str(patch).unwrap();
            settings.extend(patch);
            let config = toml::Table::try_from(Value::Object(settings)).unwrap();
            std::fs::write(instance_file(self.home), format!("[config]\n{config}"))?;
        }
        Ok(Output { code: 0, stdout: String::new(), stderr: String::new() })
    }

    fn start_daemon(&self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn overlapping_microphone_and_display_requests_persist_both_values() {
    let th = TestHome::new();
    let home = &th.home;
    std::fs::create_dir_all(home.instances_dir()).unwrap();
    std::fs::write(instance_file(home), "[config]\ndisplay = \"off\"\ntrace = true\n").unwrap();
    let (entered, writing) = sync_channel(1);
    let (finish, wait) = sync_channel(1);
    let (requested, requesting) = sync_channel(1);
    std::thread::scope(|scope| {
        let mic = scope.spawn(move || {
            let portos = Writer { home, pause: Some((entered, wait)) };
            apply(&portos, home, &Change::Microphone("Headset".to_owned()))
        });
        writing.recv_timeout(WAIT).unwrap();
        // The microphone is in the CLI write. Wait until the display reaches the
        // shared writer before letting the first CLI commit.
        let display = scope.spawn(move || {
            WAITING.set(Some(requested));
            apply(&Writer { home, pause: None }, home, &Change::Display { display: "primary".into(), understood: true })
        });
        requesting.recv_timeout(WAIT).unwrap();
        finish.send(()).unwrap();
        assert!(mic.join().unwrap()["wifediveError"].is_null());
        assert!(display.join().unwrap()["wifediveError"].is_null());
    });
    assert_eq!(Value::Object(config(home).unwrap()), json!({"display": "primary", "microphone": "Headset", "trace": true}));
}
