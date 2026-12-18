use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread::{self, ThreadId};
use std::time::Duration;

use portos_testkit::TestHome;
use portos_tray::portos::{Output, Portos, SetupStop};
use serde_json::{Value, json};

use super::{Request, User, setup_ipc};
use crate::tray::SetupCommands;

const WAIT: Duration = Duration::from_secs(10);
const OFF: &str = r#"{"cmd":"analytics","on":false,"save":"old-1"}"#;
const ON: &str = r#"{"cmd":"analytics","on":true,"save":"new-1"}"#;

struct Worker {
    instance: PathBuf,
    writes: SyncSender<(bool, ThreadId)>,
    gate: Receiver<()>,
}

impl Portos for Worker {
    fn run(&self, args: &[&str]) -> std::io::Result<Output> {
        if let ["--json", "wifedive", "analytics", choice @ ("off" | "on")] = args {
            let on = *choice == "on";
            self.writes.try_send((on, thread::current().id())).unwrap();
            if !on {
                let _ = self.gate.recv_timeout(WAIT);
            }
            std::fs::write(&self.instance, format!("[config]\nanalytics = {on}\n"))?;
            return Ok(Output::default());
        }
        Ok(Output { code: 1, ..Output::default() })
    }

    fn start_daemon(&self) -> std::io::Result<()> {
        Ok(())
    }
}

fn dispatch(setup: &SetupCommands, events: &Receiver<User>) {
    let User::PageCommand(from, body) = events.recv_timeout(WAIT).unwrap() else { panic!("expected setup IPC") };
    assert!(setup.dispatch(from, &body, |_| panic!("the queue is not full")).is_none());
}

#[test]
fn reopening_setup_reads_the_committed_choice_and_discards_old_ipc() {
    let th = TestHome::new();
    let instance = th.home.instances_dir().join("wifedive.toml");
    std::fs::write(&instance, "[config]\nanalytics = true\n").unwrap();
    let (writes, written) = mpsc::sync_channel(3);
    let (release, gate) = mpsc::sync_channel(0);
    let (reply, replies) = mpsc::sync_channel(4);
    let (post, events) = mpsc::sync_channel(1);
    let mut setup = SetupCommands::start(Worker { instance, writes, gate }, th.home.clone(), SetupStop::default(), move |from, state| {
        reply.try_send((from, state)).unwrap();
    })
    .unwrap();
    let release = release; // release the worker on unwind before setup is dropped
    let request = |msg: &str| Request::new(msg.to_owned());

    let old = setup.open();
    let old_ipc = setup_ipc(old, |event| post.try_send(event).unwrap());
    old_ipc(request(OFF));
    dispatch(&setup, &events);
    let (on, first_worker) = written.recv_timeout(WAIT).unwrap();
    assert!(!on);
    old_ipc(request(OFF)); // captured now, dispatched after the new window opens
    setup.close();
    let new = setup.open();
    dispatch(&setup, &events);
    setup.snapshot(new, |_| panic!("the queue is not full"));
    drop(release);
    let (old_from, old_reply) = replies.recv_timeout(WAIT).unwrap();
    let (new_from, snapshot) = replies.recv_timeout(WAIT).unwrap();
    assert_eq!((old_from, new_from), (old, new));
    assert!(!setup.is_current(old_from));
    assert_eq!(old_reply["save"], "old-1");
    assert!(snapshot["save"].is_null());
    assert_eq!(snapshot["wifedive"]["analytics"]["analytics"], false);
    assert_eq!((old_reply["wifediveRevision"].as_u64(), snapshot["wifediveRevision"].as_u64()), (Some(1), Some(2)));

    setup_ipc(new, |event| post.try_send(event).unwrap())(request(ON));
    dispatch(&setup, &events);
    assert_eq!(written.recv_timeout(WAIT).unwrap(), (true, first_worker));
    let (from, saved): (u64, Value) = replies.recv_timeout(WAIT).unwrap();
    assert_eq!(from, new);
    assert_eq!(saved["wifedive"]["analytics"]["analytics"], true);
    assert_eq!(saved["wifediveRevision"], json!(3));
    assert!(setup.shutdown().is_ok());
    assert!(written.try_recv().is_err(), "only the two accepted writes ran");
}
