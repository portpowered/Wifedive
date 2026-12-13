//! Port OS through its own CLI: the `portos` beside the tray, run as a
//! child for every step, so the tray holds no daemon logic of its own.
//!
//! [`ensure`] is what the tray does when it starts: the daemon is running
//! (started the way the per-user service starts it when it is not) and the
//! droid's instance exists (`portos agent setup` when it does not).

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

/// The droid's instance and route.
pub const INSTANCE: &str = "agent";
pub const ROUTE: &str = "agent/assistant";
const INTERFACE: &str = "assistant-session";

/// `portos`'s exit code when `--no-ephemeral` finds no daemon.
const NO_DAEMON: i32 = 4;
/// `portos agent setup`'s exit code when Codex is missing: the instance
/// exists, and the setup page says to install Codex.
const CODEX_MISSING: i32 = 69;

/// How long a started daemon may take to answer and start its instances.
pub const DAEMON_WAIT: Duration = Duration::from_secs(30);
/// How long the droid's instance may take to start.
pub const DROID_WAIT: Duration = Duration::from_secs(25);

/// What one `portos` run printed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Output {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    pub(crate) fn json(&self) -> Value {
        serde_json::from_str(self.stdout.trim()).unwrap_or(Value::Null)
    }

    pub(crate) fn message(&self) -> String {
        let text = if self.stderr.trim().is_empty() { &self.stdout } else { &self.stderr };
        text.trim().trim_start_matches("error: ").to_owned()
    }
}

/// Runs `portos` and starts the daemon: the real one, or a fake in tests.
pub trait Portos {
    fn run(&self, args: &[&str]) -> io::Result<Output>;
    /// Starts `portos daemon` for the home, detached, as the per-user
    /// service would; returns once it is started, not once it answers.
    fn start_daemon(&self) -> io::Result<()>;
}

/// The real `portos`, for one home.
#[derive(Debug, Clone)]
pub struct Cli {
    pub exe: PathBuf,
    /// The `--home` the tray was given, passed on; `None` lets `portos`
    /// resolve it the same way the tray did.
    pub home_arg: Option<PathBuf>,
    /// The resolved home, for the daemon's log.
    pub home: PathBuf,
}

/// `name` with this system's executable suffix.
#[must_use]
pub fn exe_name(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

/// The `portos` beside this executable (the archive, the MSI and the macOS
/// package all put them together), then on `PATH`.
#[must_use]
pub fn find_portos(beside: Option<&Path>) -> Option<PathBuf> {
    let name = exe_name("portos");
    let dirs = beside
        .map(Path::to_owned)
        .into_iter()
        .chain(std::env::var_os("PATH").map_or_else(Vec::new, |p| std::env::split_paths(&p).collect()));
    dirs.map(|d| d.join(&name)).find(|p| p.is_file())
}

/// No console window for a child of the tray, which has none (Windows).
fn quiet(command: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        /// `CREATE_NO_WINDOW`.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

impl Cli {
    fn command(&self) -> Command {
        let mut c = Command::new(&self.exe);
        if let Some(home) = &self.home_arg {
            c.arg("--home").arg(home);
        }
        quiet(&mut c);
        c
    }
}

impl Cli {
    /// Starts `portos` with `args` and every stdio piped, for a child the
    /// tray watches as it runs ([`crate::cloud::SignIn`]).
    pub fn spawn(&self, args: &[&str]) -> io::Result<std::process::Child> {
        self.command().args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()
    }
}

impl Portos for Cli {
    fn run(&self, args: &[&str]) -> io::Result<Output> {
        let o = self.command().args(args).stdin(Stdio::null()).output()?;
        Ok(Output {
            code: o.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
        })
    }

    fn start_daemon(&self) -> io::Result<()> {
        let log = self.home.join("logs").join("daemon.log");
        let mut command = if cfg!(windows) {
            // The logon task's command line (`portos service install`):
            // `portosw` runs the daemon with no console, logging to a file.
            let mut c = Command::new(self.exe.with_file_name(exe_name("portosw")));
            c.arg("--log").arg(&log).arg("daemon").arg("--home").arg(&self.home);
            c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
            c
        } else {
            // launchd and systemd run `portos daemon --home` with its output
            // in the log.
            if let Some(dir) = log.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let out = std::fs::OpenOptions::new().create(true).append(true).open(&log)?;
            let err = out.try_clone()?;
            let mut c = Command::new(&self.exe);
            c.arg("daemon").arg("--home").arg(&self.home);
            c.stdin(Stdio::null()).stdout(out).stderr(err);
            c
        };
        quiet(&mut command);
        #[cfg(unix)]
        {
            // Its own process group: quitting the tray leaves it running.
            use std::os::unix::process::CommandExt as _;
            command.process_group(0);
        }
        let mut child = command.spawn()?;
        // Reaped when it exits, so it never lingers as a zombie of the tray.
        std::thread::spawn(move || child.wait());
        Ok(())
    }
}

/// Why a step failed: a typed error like the local API's, with a `reason`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// `UNAVAILABLE` or `TIMEOUT`.
    pub kind: &'static str,
    pub reason: &'static str,
    pub message: String,
}

impl Problem {
    #[must_use]
    pub fn new(kind: &'static str, reason: &'static str, message: impl Into<String>) -> Self {
        Self { kind, reason, message: message.into() }
    }

    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({"type": self.kind, "reason": self.reason, "message": self.message})
    }
}

/// What [`ensure`] found and did.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Report {
    /// `running` (it was) or `started` (the tray started it).
    pub daemon: Option<&'static str>,
    /// `existing` or `created`.
    pub droid: Option<&'static str>,
    /// The droid instance's status (`ready`, `degraded`, ...) and error.
    pub droid_status: Option<String>,
    pub droid_error: Option<String>,
    pub problem: Option<Problem>,
}

impl Report {
    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("ok".into(), json!(self.problem.is_none()));
        m.insert("daemon".into(), json!(self.daemon));
        m.insert("droid".into(), json!({"instance": self.droid, "status": self.droid_status, "error": self.droid_error}));
        m.insert("error".into(), self.problem.as_ref().map_or(Value::Null, Problem::to_json));
        Value::Object(m)
    }
}

/// Waits until `check` gives a value, polling every `poll`, or `within` ends.
fn wait<T>(within: Duration, poll: Duration, mut check: impl FnMut() -> io::Result<Option<T>>) -> io::Result<Option<T>> {
    let deadline = Instant::now() + within;
    loop {
        if let Some(v) = check()? {
            return Ok(Some(v));
        }
        if Instant::now() >= deadline {
            return Ok(None);
        }
        std::thread::sleep(poll);
    }
}

fn unavailable(reason: &'static str, e: &io::Error) -> Problem {
    Problem::new("UNAVAILABLE", reason, format!("cannot run portos: {e}"))
}

/// The daemon's status: `Some(starting)` when it answers, `None` when no
/// daemon is running.
fn daemon_status(portos: &dyn Portos) -> Result<Option<bool>, Problem> {
    let o = portos.run(&["--no-ephemeral", "--json", "status"]).map_err(|e| unavailable("PORTOS_FAILED", &e))?;
    match o.code {
        0 => Ok(Some(o.json()["starting"] == true)),
        NO_DAEMON => Ok(None),
        _ => Err(Problem::new("UNAVAILABLE", "PORTOS_FAILED", format!("`portos status` failed: {}", o.message()))),
    }
}

/// The droid's instance from `portos instances list`, if there is one.
fn droid_instance(portos: &dyn Portos) -> Result<Option<Value>, Problem> {
    let o = portos.run(&["--no-ephemeral", "--json", "instances", "list"]).map_err(|e| unavailable("PORTOS_FAILED", &e))?;
    if o.code != 0 {
        return Err(Problem::new("UNAVAILABLE", "PORTOS_FAILED", format!("`portos instances list` failed: {}", o.message())));
    }
    Ok(o.json()["instances"].as_array().and_then(|list| list.iter().find(|i| i["id"] == INSTANCE).cloned()))
}

/// The step of the start that [`ensure_with`] is on, for the boot screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// Starting Port OS: the daemon.
    Daemon,
    /// Setting up the agent: the droid's instance.
    Droid,
}

impl Stage {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Daemon => "daemon",
            Self::Droid => "droid",
        }
    }
}

/// The tray's start: the daemon runs and the droid's instance exists.
/// `poll` is how often it checks while it waits.
pub fn ensure(portos: &dyn Portos, poll: Duration) -> Report {
    ensure_with(portos, poll, &mut |_| {})
}

/// [`ensure`], telling `stage` each step as it begins.
pub fn ensure_with(portos: &dyn Portos, poll: Duration, stage: &mut dyn FnMut(Stage)) -> Report {
    let mut report = Report::default();
    if let Err(p) = ensure_steps(portos, poll, &mut report, stage) {
        report.problem = Some(p);
    }
    report
}

fn ensure_steps(portos: &dyn Portos, poll: Duration, report: &mut Report, stage: &mut dyn FnMut(Stage)) -> Result<(), Problem> {
    // The daemon.
    stage(Stage::Daemon);
    let starting = if let Some(starting) = daemon_status(portos)? {
        report.daemon = Some("running");
        starting
    } else {
        portos.start_daemon().map_err(|e| Problem::new("UNAVAILABLE", "DAEMON_START_FAILED", format!("cannot start the daemon: {e}")))?;
        report.daemon = Some("started");
        true
    };
    if starting {
        let mut last = None;
        let ready = wait(DAEMON_WAIT, poll, || {
            last = Some(daemon_status(portos));
            Ok(match &last {
                Some(Ok(Some(false))) => Some(()),
                _ => None,
            })
        })
        .unwrap_or(None);
        if ready.is_none() {
            if let Some(Err(p)) = last {
                return Err(p);
            }
            return Err(Problem::new(
                "TIMEOUT",
                "DAEMON_TIMEOUT",
                format!("the daemon did not answer within {} seconds; see its log (portos logs)", DAEMON_WAIT.as_secs()),
            ));
        }
    }

    // The droid.
    stage(Stage::Droid);
    if droid_instance(portos)?.is_some() {
        report.droid = Some("existing");
    } else {
        let o = portos.run(&["--json", "agent", "setup"]).map_err(|e| unavailable("DROID_SETUP_FAILED", &e))?;
        if o.code != 0 && o.code != CODEX_MISSING {
            return Err(Problem::new("UNAVAILABLE", "DROID_SETUP_FAILED", format!("`portos agent setup` failed: {}", o.message())));
        }
        report.droid = Some("created");
    }
    let mut last = None;
    let _ = wait(DROID_WAIT, poll, || {
        let found = droid_instance(portos).ok().flatten();
        let settled = found.as_ref().is_some_and(|i| i["status"] != "starting");
        last = found;
        Ok(settled.then_some(()))
    });
    report.droid_status = last.as_ref().and_then(|i| i["status"].as_str()).map(str::to_owned);
    report.droid_error = last.as_ref().and_then(|i| i["error"].as_str()).map(str::to_owned);
    Ok(())
}

/// Shows the droid once its instance has settled: after a config change,
/// which restarts it, the new one answers. `poll` as in [`ensure`].
pub fn show_droid_when_up(portos: &dyn Portos, poll: Duration) -> Result<(), Problem> {
    let _ = wait(DROID_WAIT, poll, || Ok(droid_instance(portos).ok().flatten().filter(|i| i["status"] != "starting").map(|_| ())));
    droid_message(portos, "show-avatar")
}

/// Sends one of the droid's Port OS Desktop messages (`show-avatar`,
/// `close-avatar`) through the local API.
pub fn droid_message(portos: &dyn Portos, message: &str) -> Result<(), Problem> {
    let o = portos
        .run(&["--no-ephemeral", "--json", "devices", "control", ROUTE, INTERFACE, message])
        .map_err(|e| unavailable("PORTOS_FAILED", &e))?;
    if o.code == 0 {
        Ok(())
    } else {
        Err(Problem::new("UNAVAILABLE", "DROID_UNREACHABLE", format!("the droid did not take {message}: {}", o.message())))
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::VecDeque;

    use super::*;

    /// A scripted `portos`: each command name answers from its own queue
    /// (the last answer repeats), and every call is recorded.
    #[derive(Default)]
    struct Fake {
        answers: RefCell<Vec<(&'static str, VecDeque<Output>)>>,
        calls: RefCell<Vec<String>>,
        starts: RefCell<usize>,
        start_fails: bool,
    }

    fn out(code: i32, stdout: &str) -> Output {
        Output { code, stdout: stdout.into(), stderr: String::new() }
    }

    impl Fake {
        fn on(self, command: &'static str, answers: Vec<Output>) -> Self {
            self.answers.borrow_mut().push((command, answers.into()));
            self
        }

        fn called(&self, command: &str) -> usize {
            self.calls.borrow().iter().filter(|c| c.contains(command)).count()
        }
    }

    impl Portos for Fake {
        fn run(&self, args: &[&str]) -> io::Result<Output> {
            let line = args.join(" ");
            self.calls.borrow_mut().push(line.clone());
            let mut answers = self.answers.borrow_mut();
            let (_, queue) =
                answers.iter_mut().find(|(c, _)| line.contains(c)).ok_or_else(|| io::Error::other(format!("unexpected {line}")))?;
            let answer = if queue.len() > 1 { queue.pop_front() } else { queue.front().cloned() };
            answer.ok_or_else(|| io::Error::other("no answer"))
        }

        fn start_daemon(&self) -> io::Result<()> {
            *self.starts.borrow_mut() += 1;
            if self.start_fails { Err(io::Error::other("no portosw")) } else { Ok(()) }
        }
    }

    const READY: &str = r#"{"starting": false, "daemon": true}"#;
    const WITH_DROID: &str = r#"{"instances": [{"id": "agent", "status": "ready"}]}"#;

    #[test]
    fn a_running_daemon_and_droid_are_left_alone() {
        let fake = Fake::default().on("status", vec![out(0, READY)]).on("instances list", vec![out(0, WITH_DROID)]);
        let r = ensure(&fake, Duration::ZERO);
        assert_eq!(r.problem, None);
        assert_eq!((r.daemon, r.droid, r.droid_status.as_deref()), (Some("running"), Some("existing"), Some("ready")));
        assert_eq!(*fake.starts.borrow(), 0);
        assert_eq!(fake.called("agent setup"), 0);
        assert_eq!(r.to_json()["ok"], true);
    }

    #[test]
    fn no_daemon_starts_one_and_waits_for_it() {
        let fake = Fake::default()
            .on("status", vec![out(4, ""), out(4, ""), out(0, r#"{"starting": true}"#), out(0, READY)])
            .on("instances list", vec![out(0, r#"{"instances": [{"id": "agent", "status": "starting"}]}"#), out(0, WITH_DROID)]);
        let r = ensure(&fake, Duration::ZERO);
        assert_eq!(r.problem, None, "{r:?}");
        assert_eq!(r.daemon, Some("started"));
        assert_eq!(*fake.starts.borrow(), 1);
        assert_eq!(r.droid_status.as_deref(), Some("ready"), "waits for the droid to start");
    }

    #[test]
    fn no_droid_runs_agent_setup_even_without_codex() {
        let fake = Fake::default()
            .on("status", vec![out(0, READY)])
            .on("instances list", vec![out(0, r#"{"instances": []}"#), out(0, WITH_DROID)])
            .on("agent setup", vec![out(69, "{}")]);
        let r = ensure(&fake, Duration::ZERO);
        assert_eq!(r.problem, None, "{r:?}");
        assert_eq!(r.droid, Some("created"));
        assert_eq!(fake.called("--json agent setup"), 1);
    }

    #[test]
    fn the_start_reports_each_stage() {
        let fake = Fake::default()
            .on("status", vec![out(4, ""), out(0, READY)])
            .on("instances list", vec![out(0, r#"{"instances": []}"#), out(0, WITH_DROID)])
            .on("agent setup", vec![out(0, "{}")]);
        let mut stages = vec![];
        let r = ensure_with(&fake, Duration::ZERO, &mut |s| stages.push(s));
        assert_eq!(r.problem, None, "{r:?}");
        assert_eq!(stages, [Stage::Daemon, Stage::Droid]);

        // A failed start stops at the stage that failed.
        let fake = Fake { start_fails: true, ..Fake::default() }.on("status", vec![out(4, "")]);
        let mut stages = vec![];
        let r = ensure_with(&fake, Duration::ZERO, &mut |s| stages.push(s));
        assert_eq!(r.problem.map(|p| p.reason), Some("DAEMON_START_FAILED"));
        assert_eq!(stages, [Stage::Daemon]);
    }

    #[test]
    fn failures_are_typed() {
        let fake = Fake { start_fails: true, ..Fake::default() }.on("status", vec![out(4, "")]);
        let r = ensure(&fake, Duration::ZERO);
        assert_eq!(r.problem.as_ref().map(|p| p.reason), Some("DAEMON_START_FAILED"));
        assert_eq!(r.to_json()["error"]["type"], "UNAVAILABLE");
        assert_eq!(r.to_json()["ok"], false);

        let fake = Fake::default()
            .on("status", vec![out(0, READY)])
            .on("instances list", vec![out(0, r#"{"instances": []}"#)])
            .on("agent setup", vec![Output { code: 1, stdout: String::new(), stderr: "error: the agent plugin is not bundled".into() }]);
        let p = ensure(&fake, Duration::ZERO).problem.unwrap();
        assert_eq!(p.reason, "DROID_SETUP_FAILED");
        assert!(p.message.ends_with("the agent plugin is not bundled"), "{}", p.message);

        let fake = Fake::default().on("status", vec![out(1, "")]);
        assert_eq!(ensure(&fake, Duration::ZERO).problem.map(|p| p.reason), Some("PORTOS_FAILED"));
    }

    #[test]
    fn droid_messages_go_to_the_droids_route() {
        let fake = Fake::default().on("devices control", vec![out(0, "{}")]);
        droid_message(&fake, "show-avatar").unwrap();
        assert_eq!(fake.calls.borrow()[0], "--no-ephemeral --json devices control agent/assistant assistant-session show-avatar");
        let fake = Fake::default().on("devices control", vec![out(1, "")]);
        assert_eq!(droid_message(&fake, "show-avatar").unwrap_err().reason, "DROID_UNREACHABLE");
    }
}
