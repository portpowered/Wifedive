use std::io::{self, Read as _};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::process::{Command as Process, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use portos_testkit::{TestHome, workspace_bin};

use super::*;
use crate::instance::{self, Launch};
use crate::portos::Output;
use crate::portos::bounded::{SetupChild, run_child, spawn};
use tokio_util::sync::CancellationToken;

const CHILD: &str = "PORTOS_HELD_SETUP_CLI";
const WAIT: Duration = Duration::from_secs(10);
const SAVE: &str = r#"{"cmd":"analytics","on":false,"save":"held-1"}"#;

struct HeldCli {
    listener: SocketAddr,
    writes: Arc<AtomicUsize>,
    exited: SyncSender<ExitStatus>,
    stop: SetupStop,
}

impl Portos for HeldCli {
    fn run(&self, args: &[&str]) -> io::Result<Output> {
        if args != ["--json", "wifedive", "analytics", "off"] {
            return Ok(Output { code: 1, ..Output::default() });
        }
        self.writes.fetch_add(1, Ordering::AcqRel);
        let mut process = Process::new(std::env::current_exe()?);
        process.args(["--exact", "setup_commands::tests::held_setup_cli_fixture"]).env(CHILD, self.listener.to_string());
        tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
            let mut child = spawn(process)?;
            let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
            let output = run_child(&mut child, stdout, stderr, &self.stop).await;
            // Check the OS child handle before the setup job returns and quit can acknowledge.
            let status = child.try_wait()?.expect("the CLI exited before setup shutdown");
            self.exited.try_send(status).unwrap();
            Ok(output)
        })
    }

    fn start_daemon(&self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn held_setup_cli_fixture() {
    let Ok(address) = std::env::var(CHILD) else { return };
    let mut connection = TcpStream::connect(address).unwrap();
    // The parent keeps this connection open through shutdown; a normal run cannot finish first.
    connection.set_read_timeout(Some(WAIT * 2)).unwrap();
    assert_eq!(connection.read(&mut [0]).unwrap(), 0);
}

fn accept(listener: &TcpListener) -> TcpStream {
    listener.set_nonblocking(true).unwrap();
    let deadline = Instant::now() + WAIT;
    loop {
        match listener.accept() {
            Ok((stream, _)) => return stream,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                assert!(Instant::now() < deadline, "the setup CLI never started");
                thread::park_timeout(Duration::from_millis(10));
            }
            Err(e) => panic!("accepting the setup CLI connection failed: {e}"),
        }
    }
}

#[test]
fn quitting_setup_reaps_a_held_cli_and_discards_the_bounded_queue() {
    let th = TestHome::new();
    std::fs::write(th.home.instances_dir().join("wifedive.toml"), "[config]\nanalytics = true\n").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let writes = Arc::new(AtomicUsize::new(0));
    let stop = SetupStop::default();
    let (exited, confirmed) = mpsc::sync_channel(1);
    let cli = HeldCli { listener: listener.local_addr().unwrap(), writes: writes.clone(), exited, stop: stop.clone() };
    let mut setup = SetupCommands::start(cli, th.home.clone(), stop, |_, _| panic!("the held CLI must be cancelled")).unwrap();
    let from = setup.open();
    assert!(setup.dispatch(from, SAVE, |_| panic!("the first save fits")).is_none());
    let _connection = accept(&listener);
    for _ in 0..QUEUE_CAPACITY {
        assert!(setup.dispatch(from, SAVE, |_| panic!("queued save fits")).is_none());
    }
    let mut refused = Value::Null;
    assert!(setup.dispatch(from, SAVE, |state| refused = state).is_none());
    assert_eq!(refused["save"], "held-1");
    assert_eq!(refused["wifediveError"]["type"], "OVERLOADED");
    assert_eq!(refused["wifediveError"]["reason"], "WIFEDIVE_SETUP_BUSY");
    setup.snapshot(from, |state| assert_eq!(state["wifediveRefreshError"]["reason"], "WIFEDIVE_SETUP_BUSY"));

    let (shutdown, code) = remote_quit(&th, &mut setup);
    shutdown.unwrap();
    assert!(!confirmed.try_recv().unwrap().success(), "quit terminated the held CLI");
    assert_eq!(code, Some(0));
    assert_eq!(writes.load(Ordering::Acquire), 1, "quit discarded all waiting saves");
}

fn remote_quit(th: &TestHome, setup: &mut SetupCommands) -> (Result<(), Problem>, Option<i32>) {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    let (requests, received) = mpsc::sync_channel(1);
    let stop = CancellationToken::new();
    let (_owner, mut client) = {
        let _runtime = rt.enter();
        let owner = instance::listen(
            &th.home,
            move |request| requests.try_send(request).unwrap_or_else(|_| panic!("unexpected tray request")),
            stop.clone(),
        )
        .unwrap();
        let client = tokio::process::Command::new(workspace_bin("portos-tray"))
            .arg("--home")
            .arg(th.path())
            .arg("--quit")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        (owner, client)
    };
    let Launch::Quit(quit) = received.recv_timeout(WAIT).unwrap() else { panic!("expected a tray quit") };
    let result = quit.handle(setup, &stop, || {});
    let code = rt.block_on(client.wait()).unwrap().code();
    (result, code)
}

#[derive(Clone, Copy)]
enum CleanupFailure {
    Kill,
    Wait,
}

struct FailingChild {
    failure: CleanupFailure,
    started: Option<SyncSender<()>>,
}

impl SetupChild for FailingChild {
    fn start_kill(&mut self) -> io::Result<()> {
        match self.failure {
            CleanupFailure::Kill => Err(io::ErrorKind::PermissionDenied.into()),
            CleanupFailure::Wait => Ok(()),
        }
    }

    async fn wait(&mut self) -> io::Result<ExitStatus> {
        if let Some(started) = self.started.take() {
            started.try_send(()).unwrap();
            std::future::pending().await
        } else {
            Err(io::ErrorKind::PermissionDenied.into())
        }
    }
}

struct FailingCli {
    stop: SetupStop,
    failure: CleanupFailure,
    started: SyncSender<()>,
}

impl Portos for FailingCli {
    fn run(&self, args: &[&str]) -> io::Result<Output> {
        assert_eq!(args, ["--json", "wifedive", "analytics", "off"]);
        let mut child = FailingChild { failure: self.failure, started: Some(self.started.clone()) };
        Ok(tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(run_child(
            &mut child,
            None::<tokio::io::Empty>,
            None::<tokio::io::Empty>,
            &self.stop,
        )))
    }

    fn start_daemon(&self) -> io::Result<()> {
        unreachable!("setup only saves the choice")
    }
}

#[test]
fn quit_reports_kill_and_wait_failures_to_the_caller() {
    for (failure, message) in [
        (CleanupFailure::Kill, "Could not terminate the Wifedive setup command."),
        (CleanupFailure::Wait, "Could not wait for the Wifedive setup command to exit."),
    ] {
        let th = TestHome::new();
        std::fs::write(th.home.instances_dir().join("wifedive.toml"), "[config]\nanalytics = true\n").unwrap();
        let (started, running) = mpsc::sync_channel(1);
        let stop = SetupStop::default();
        let cli = FailingCli { stop: stop.clone(), failure, started };
        let mut setup = SetupCommands::start(cli, th.home.clone(), stop, |_, _| panic!("quit closes the page")).unwrap();
        let from = setup.open();
        assert!(setup.dispatch(from, SAVE, |_| panic!("the save fits")).is_none());
        running.recv_timeout(WAIT).unwrap();

        let (shutdown, code) = remote_quit(&th, &mut setup);
        let error = shutdown.unwrap_err();
        assert_eq!((error.kind, error.reason), ("OUTCOME_UNKNOWN", "WIFEDIVE_SETUP_OUTCOME_UNKNOWN"));
        assert_eq!(error.message, message);
        assert_eq!(code, Some(6));
    }
}

#[test]
fn bundled_provisioning_runs_after_accepted_page_saves() {
    // Observe calls from the one setup thread through a bounded channel.
    struct Worker(SyncSender<&'static str>);
    impl Portos for Worker {
        fn run(&self, args: &[&str]) -> io::Result<Output> {
            let stdout = if args == WIFEDIVE_PROVISION_ARGS {
                self.0.try_send("provision").unwrap();
                r#"{"configured":false}"#
            } else {
                if args == ["--json", "wifedive", "analytics", "off"] {
                    self.0.try_send("save").unwrap();
                }
                "{}"
            };
            Ok(Output { stdout: stdout.into(), ..Output::default() })
        }

        fn start_daemon(&self) -> io::Result<()> {
            panic!("provisioning must leave daemon startup to the caller")
        }
    }

    let th = TestHome::new();
    std::fs::write(th.home.instances_dir().join("wifedive.toml"), "[config]\nanalytics = true\n").unwrap();
    let (sent, observed) = mpsc::sync_channel(2);
    let mut setup = SetupCommands::start(Worker(sent), th.home.clone(), SetupStop::default(), |_, _| {}).unwrap();
    let from = setup.open();
    assert!(setup.dispatch(from, SAVE, |_| panic!("the save fits")).is_none());
    let provision = setup.provisioner()().unwrap();
    setup.shutdown().unwrap();
    assert_eq!(provision.json()["configured"], false);
    assert_eq!(observed.try_iter().collect::<Vec<_>>(), ["save", "provision"]);
}
