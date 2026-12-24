//! W21 Analytics (plan §9.4), end to end: `portos wifedive analytics off` while a usage-statistics
//! request is under way, through a real daemon running this crate's worker (built with `test-util`,
//! so its sender reaches only the fake GA4 endpoint on loopback, never Google). The request's
//! connection is closed by the stop, well before the 3 s a request may take, and nothing is sent
//! again: not a retry, not a request at exit, nothing once the instance is back with statistics
//! off. Needs `cargo build --workspace` first (for `portos`).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::time::{Duration, Instant};

use portos_testkit::{FakeGa, NO_ANALYTICS_ENDPOINT, TestHome, workspace_bin};
use serde_json::Value;

const LIMIT: Duration = Duration::from_secs(30);

fn portos(home: &Path) -> Command {
    let mut c = Command::new(workspace_bin("portos"));
    c.arg("--home").arg(home).env_remove("PORTOS_HOME").env("PORTOS_LOG", "warn").stdin(Stdio::null());
    c.env_remove("DO_NOT_TRACK").env_remove("WIFEDIVE_NO_ANALYTICS");
    c
}

fn run(home: &Path, args: &[&str]) -> Output {
    portos(home).args(args).output().unwrap()
}

fn json(o: &Output) -> Value {
    serde_json::from_slice(&o.stdout).unwrap_or(Value::Null)
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + LIMIT;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20)); // a poll interval inside a deadline loop
    }
}

/// Stops the daemon cleanly so it shuts its worker down before the test home is removed.
struct Daemon<'a> {
    child: Option<Child>,
    stopper: Option<Child>,
    home: &'a Path,
}

impl Daemon<'_> {
    fn stop(&mut self, budget: Duration, launch_stop: impl FnOnce(&Path) -> io::Result<Child>) -> io::Result<Option<ExitStatus>> {
        let deadline = Instant::now() + budget;
        let Some(daemon) = &mut self.child else { return Ok(None) };
        if let Ok(Some(status)) = daemon.try_wait() {
            self.child = None;
            return Ok(Some(status));
        }
        let result = launch_stop(self.home).and_then(|stop| {
            let stop = self.stopper.insert(stop);
            wait_for_stop(stop, daemon, deadline)
        });
        if matches!(result, Ok(Some(_))) {
            self.stopper = None;
            self.child = None;
        } else {
            reap_children([&mut self.stopper, &mut self.child], deadline)?;
        }
        result
    }
}

fn portos_stop(home: &Path) -> io::Result<Child> {
    portos(home).arg("stop").stdout(Stdio::null()).stderr(Stdio::null()).spawn()
}

fn wait_for_stop(stop: &mut Child, daemon: &mut Child, deadline: Instant) -> io::Result<Option<ExitStatus>> {
    // Reserve time for terminating and reaping both processes if graceful shutdown stalls.
    let graceful_by = deadline.checked_sub(Duration::from_secs(1)).unwrap_or(deadline);
    while Instant::now() < graceful_by {
        let (stop, daemon) = (stop.try_wait()?, daemon.try_wait()?);
        if stop.is_some_and(|status| !status.success()) {
            break;
        }
        if let (Some(_), Some(status)) = (stop, daemon) {
            return Ok(Some(status));
        }
        poll_until(graceful_by);
    }
    Ok(None)
}

trait StopChild {
    fn kill(&mut self) -> io::Result<()>;
    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>>;
}

impl StopChild for Child {
    fn kill(&mut self) -> io::Result<()> {
        self.kill()
    }

    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.try_wait()
    }
}

fn reap_children<C: StopChild>(mut children: [&mut Option<C>; 2], deadline: Instant) -> io::Result<()> {
    for child in children.iter_mut().filter_map(|slot| slot.as_mut()) {
        // A kill can race with exit. Only the subsequent wait can confirm cleanup.
        let _ = child.kill();
    }
    // Each child is looked at once even if this thread was held up past the deadline.
    loop {
        for slot in &mut children {
            if let Some(child) = slot.as_mut()
                && matches!(child.try_wait(), Ok(Some(_)))
            {
                **slot = None;
            }
        }
        if children.iter().all(|slot| slot.is_none()) {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "could not confirm analytics fixture process exit within the stop budget"));
        }
        poll_until(deadline);
    }
}

fn poll_until(deadline: Instant) {
    std::thread::park_timeout(deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(20)));
}

impl Drop for Daemon<'_> {
    fn drop(&mut self) {
        if self.stopper.is_none() {
            let _ = self.stop(LIMIT, portos_stop);
        }
        // A failed stop keeps the unreaped handles for test teardown.
        if self.child.is_some() || self.stopper.is_some() {
            let _ = reap_children([&mut self.stopper, &mut self.child], Instant::now() + LIMIT);
        }
    }
}

fn ready(home: &Path) -> bool {
    let v = json(&run(home, &["--no-ephemeral", "--json", "status"]));
    v["starting"] == false && v["instances"]["ready"] == v["instances"]["configured"]
}

#[test]
fn analytics_off_closes_a_request_under_way_and_nothing_is_sent_again() {
    let fake = FakeGa::start().unwrap();
    fake.hang();
    let th = TestHome::new();
    th.install_wifedive(Path::new(env!("CARGO_BIN_EXE_portos-skydive-worker")), "http://127.0.0.1:9");
    let file = th.home.instances_dir().join("wifedive.toml");
    let body = std::fs::read_to_string(&file).unwrap().replace(NO_ANALYTICS_ENDPOINT, &fake.endpoint());
    std::fs::write(&file, body).unwrap();
    let daemon = portos(th.path()).arg("daemon").env_remove("CODEX_HOME").stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let mut daemon = Daemon { child: Some(daemon), stopper: None, home: th.path() };
    wait_until("the daemon to be ready", || ready(th.path()));

    let recorded = run(th.path(), &["--json", "wifedive", "analytics", "record", r#"{"event":"wd_feature","name":"screen"}"#]);
    assert_eq!(json(&recorded)["recorded"], true, "{}", String::from_utf8_lossy(&recorded.stderr));
    wait_until("the request to reach the fake", || fake.requests().len() == 1);
    assert_eq!(fake.closed(), 0);
    let deadline = fake.requests()[0].deadline.expect("the test worker supplies its absolute deadline");

    let off = run(th.path(), &["wifedive", "analytics", "off"]);
    assert!(off.status.success(), "{}", String::from_utf8_lossy(&off.stderr));
    wait_until("the request's connection to close", || fake.closed() == 1);
    assert!(
        fake.closed_at()[0] + Duration::from_millis(100) < deadline,
        "the connection closed before the request's deadline, including client initialization"
    );
    wait_until("the instance to be back", || ready(th.path()));
    let status = json(&run(th.path(), &["--json", "wifedive", "analytics"]));
    assert_eq!((&status["analytics"], &status["clientId"]), (&Value::Bool(false), &Value::Null), "{status}");
    let again = run(th.path(), &["--json", "wifedive", "analytics", "record", r#"{"event":"wd_feature","name":"screen"}"#]);
    assert_eq!(json(&again)["recorded"], false, "off: nothing is queued");
    assert_eq!(fake.requests().len(), 1, "no retry, no request at exit, nothing after");
    assert!(daemon.stop(LIMIT, portos_stop).unwrap().is_some_and(|s| s.success()), "portos stop shut down the daemon and its worker");
}

#[path = "analytics/stop_fixture.rs"]
mod stop_fixture;
