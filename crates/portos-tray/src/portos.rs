//! Port OS through its own CLI: the `portos` beside the tray, run as a
//! child for every step, so the tray holds no daemon logic of its own.
//!
//! [`ensure`] is what the tray does when it starts: the daemon is running
//! (started the way the per-user service starts it when it is not) and the
//! bundled wifedive and droid instances are set up.

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

pub(crate) mod bounded;
pub(crate) use bounded::setup_outcome_unknown;
pub use bounded::{BoundedCli, EXIT_OUTCOME_UNKNOWN, SetupStop};

/// The droid's instance and route.
pub const INSTANCE: &str = "agent";
pub const ROUTE: &str = "agent/assistant";
const INTERFACE: &str = "assistant-session";
pub(crate) const WIFEDIVE_PROVISION_ARGS: &[&str] = &["--json", "wifedive", "setup-bundled"];

/// `portos`'s exit code when `--no-ephemeral` finds no daemon.
const NO_DAEMON: i32 = 4;
/// The CLI exit code for a command whose outcome was not confirmed.
pub const OUTCOME_UNKNOWN: u8 = 6;
/// Setup installed the droid, but its provider still needs a credential or Codex.
const DROID_NOT_READY: i32 = 69;

/// The initial provider only affects creation. Leave an existing droid alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FirstVoice {
    ChatGpt,
    Grok,
}

/// How long a started daemon may take to answer and start its instances.
pub const DAEMON_WAIT: Duration = Duration::from_secs(30);
/// How long the droid's instance may take to start.
pub const DROID_WAIT: Duration = Duration::from_secs(25);
/// How often [`Portos::run_within`] looks whether its child has exited.
const CHILD_POLL: Duration = Duration::from_millis(20);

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

    fn wifedive_setup_problem(&self) -> Option<Problem> {
        self.stderr.lines().rev().filter_map(|line| serde_json::from_str::<Value>(line).ok()).find_map(|line| {
            let error = &line["error"];
            (error["reason"] == WIFEDIVE_SETUP_FAILED)
                .then(|| Problem::new("UNAVAILABLE", WIFEDIVE_SETUP_FAILED, error["message"].as_str().unwrap_or_default()))
        })
    }
}

/// Runs `portos` and starts the daemon: the real one, or a fake in tests.
pub trait Portos {
    fn run(&self, args: &[&str]) -> io::Result<Output>;
    /// [`Portos::run`], stopped (and the child killed) after `within`: an
    /// [`io::ErrorKind::TimedOut`] error then. A fake that answers at once
    /// need not override it.
    fn run_within(&self, args: &[&str], within: Duration) -> io::Result<Output> {
        let _ = within;
        self.run(args)
    }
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
    /// The API key is passed over stdin only. The child cannot emit its
    /// value into the tray log or onto the settings page.
    pub(crate) fn store_grok_key(&self, key: &str) -> io::Result<()> {
        use std::io::Write as _;
        let args = ["secrets", "set", INSTANCE, crate::settings::editable::GROK_KEY];
        let mut child = self.command(&args).args(args).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
        let written =
            child.stdin.take().ok_or(io::Error::from(io::ErrorKind::BrokenPipe)).and_then(|mut pipe| pipe.write_all(key.as_bytes()));
        let status = child.wait()?;
        written?;
        if !status.success() {
            return Err(io::Error::other("could not store the Grok API key"));
        }
        Ok(())
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(&self.exe);
        if let Some(home) = &self.home_arg {
            c.arg("--home").arg(home);
        }
        quiet(&mut c);
        if args == WIFEDIVE_PROVISION_ARGS
            || args.starts_with(&["--json", "agent", "settings", "set"])
            || args.contains(&"--wifedive-default")
            || args == crate::wifedive_settings::DELETE_ARGS
            || args == crate::wifedive_settings::FORGET_ARGS
            || args.starts_with(&crate::timings::TIMELINE_ARGS)
        {
            c.env("PORTOS_ERROR_FORMAT", "json");
        }
        c
    }
}

impl Portos for Cli {
    fn run(&self, args: &[&str]) -> io::Result<Output> {
        let mut command = self.command(args);
        let o = command.args(args).stdin(Stdio::null()).output()?;
        Ok(Output {
            code: o.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
        })
    }

    fn run_within(&self, args: &[&str], within: Duration) -> io::Result<Output> {
        let mut command = self.command(args);
        let mut child = command.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        let (stdout, stderr) = (reader(child.stdout.take()), reader(child.stderr.take()));
        let status = wait(within, CHILD_POLL, || child.try_wait());
        let Ok(Some(status)) = status else {
            // Hung or unknown: stopped and reaped, never left running behind the tray.
            let _ = child.kill();
            let _ = child.wait();
            return Err(status.err().unwrap_or_else(|| io::Error::from(io::ErrorKind::TimedOut)));
        };
        let text = |reader: std::thread::JoinHandle<String>| reader.join().unwrap_or_default();
        Ok(Output { code: status.code().unwrap_or(-1), stdout: text(stdout), stderr: text(stderr) })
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
            let mut c = Command::new(&self.exe);
            c.arg("daemon").arg("--home").arg(&self.home);
            c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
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
    /// The JSON-RPC error type.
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

/// Reads all of a child's pipe on its own thread, so a full pipe never stalls the child.
fn reader(pipe: Option<impl io::Read + Send + 'static>) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut bytes);
        }
        String::from_utf8_lossy(&bytes).into_owned()
    })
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
fn instance(portos: &dyn Portos, id: &str) -> Result<Option<Value>, Problem> {
    let o = portos.run(&["--no-ephemeral", "--json", "instances", "list"]).map_err(|e| unavailable("PORTOS_FAILED", &e))?;
    if o.code != 0 {
        return Err(Problem::new("UNAVAILABLE", "PORTOS_FAILED", format!("`portos instances list` failed: {}", o.message())));
    }
    Ok(o.json()["instances"].as_array().and_then(|list| list.iter().find(|i| i["id"] == id).cloned()))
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
    ensure_with_provisioning(portos, poll, stage, || portos.run(WIFEDIVE_PROVISION_ARGS))
}

/// [`ensure`], with bundled provisioning supplied by the tray's setup worker.
pub fn ensure_with_provisioning(
    portos: &dyn Portos,
    poll: Duration,
    stage: &mut dyn FnMut(Stage),
    provision: impl FnOnce() -> io::Result<Output>,
) -> Report {
    ensure_for_voice(portos, poll, stage, provision, FirstVoice::ChatGpt)
}

/// A new desktop profile chooses a provider before its droid runs for the first time.
pub fn ensure_for_voice(
    portos: &dyn Portos,
    poll: Duration,
    stage: &mut dyn FnMut(Stage),
    provision: impl FnOnce() -> io::Result<Output>,
    voice: FirstVoice,
) -> Report {
    let mut report = Report::default();
    if let Err(p) = ensure_steps(portos, poll, &mut report, stage, provision, voice) {
        report.problem = Some(p);
    }
    report
}

fn ensure_steps(
    portos: &dyn Portos,
    poll: Duration,
    report: &mut Report,
    stage: &mut dyn FnMut(Stage),
    provision: impl FnOnce() -> io::Result<Output>,
    voice: FirstVoice,
) -> Result<(), Problem> {
    stage(Stage::Daemon);
    let daemon = daemon_status(portos)?;
    let wifedive = setup_wifedive(provision())?;
    ensure_daemon(portos, poll, report, daemon)?;
    if let Some(setup) = &wifedive {
        ensure_wifedive(portos, setup, daemon.is_some())?;
    }

    stage(Stage::Droid);
    if let Some(droid) = instance(portos, INSTANCE)? {
        if droid["plugin"] != "agent" {
            return Err(Problem::new("INVALID_CONFIG", "DROID_SETUP_FAILED", "The instance ID 'agent' belongs to a different plugin."));
        }
        report.droid = Some("existing");
    } else {
        let mut args = vec!["--json", "agent", "setup"];
        if voice == FirstVoice::Grok {
            args.push("--grok-default");
        } else if wifedive.is_some_and(|setup| setup.default_voice) {
            args.push("--wifedive-default");
        }
        let o = portos.run(&args).map_err(|e| unavailable("DROID_SETUP_FAILED", &e))?;
        if o.code == i32::from(OUTCOME_UNKNOWN) {
            return Err(Problem::new("OUTCOME_UNKNOWN", "DROID_SETUP_FAILED", "The daemon did not confirm whether it set up the droid."));
        }
        if o.code != 0 && o.code != DROID_NOT_READY {
            if let Some(problem) = o.wifedive_setup_problem() {
                return Err(problem);
            }
            return Err(Problem::new("UNAVAILABLE", "DROID_SETUP_FAILED", format!("`portos agent setup` failed: {}", o.message())));
        }
        report.droid = Some("created");
    }
    let mut last = None;
    let _ = wait(DROID_WAIT, poll, || {
        let found = instance(portos, INSTANCE).ok().flatten();
        let settled = found.as_ref().is_some_and(|i| i["status"] != "starting");
        last = found;
        Ok(settled.then_some(()))
    });
    report.droid_status = last.as_ref().and_then(|i| i["status"].as_str()).map(str::to_owned);
    report.droid_error = last.as_ref().and_then(|i| i["error"].as_str()).map(str::to_owned);
    Ok(())
}

fn ensure_daemon(portos: &dyn Portos, poll: Duration, report: &mut Report, daemon: Option<bool>) -> Result<(), Problem> {
    let starting = if let Some(starting) = daemon {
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

    Ok(())
}

const WIFEDIVE_SETUP_FAILED: &str = "WIFEDIVE_SETUP_FAILED";
const WIFEDIVE: &str = "wifedive";

struct WifediveSetup {
    version: String,
    changed: bool,
    default_voice: bool,
}

fn setup_wifedive(output: io::Result<Output>) -> Result<Option<WifediveSetup>, Problem> {
    let o = output.map_err(|e| unavailable(WIFEDIVE_SETUP_FAILED, &e))?;
    if o.code == EXIT_OUTCOME_UNKNOWN {
        return Err(Problem::new("OUTCOME_UNKNOWN", WIFEDIVE_SETUP_FAILED, "The CLI did not confirm whether it provisioned Wifedive."));
    }
    if o.code == 0 {
        let state = o.json();
        match (state["configured"].as_bool(), state["version"].as_str(), state["changed"].as_bool(), state["defaultVoice"].as_bool()) {
            (Some(false), ..) => return Ok(None),
            (Some(true), Some(version), Some(changed), Some(default_voice)) => {
                return Ok(Some(WifediveSetup { version: version.to_owned(), changed, default_voice }));
            }
            _ => {}
        }
    }
    Err(o.wifedive_setup_problem().unwrap_or_else(|| {
        Problem::new("UNAVAILABLE", WIFEDIVE_SETUP_FAILED, "Could not prepare the bundled wifedive release and droid voice.")
    }))
}

fn ensure_wifedive(portos: &dyn Portos, setup: &WifediveSetup, was_running: bool) -> Result<(), Problem> {
    let ready = || {
        instance(portos, WIFEDIVE)
            .is_ok_and(|i| i.is_some_and(|i| i["status"] == "ready" && i["plugin"] == WIFEDIVE && i["version"] == setup.version))
    };
    if was_running && (setup.changed || !ready()) {
        apply_wifedive(portos)?;
    }
    if ready() {
        return Ok(());
    }
    Err(Problem::new("UNAVAILABLE", WIFEDIVE_SETUP_FAILED, "The wifedive instance is not ready. Check the daemon log."))
}

fn apply_wifedive(portos: &dyn Portos) -> Result<(), Problem> {
    let o = portos.run(&["--no-ephemeral", "--json", "config", "apply"]).map_err(|e| unavailable(WIFEDIVE_SETUP_FAILED, &e))?;
    if o.code == i32::from(OUTCOME_UNKNOWN) {
        return Err(Problem::new(
            "OUTCOME_UNKNOWN",
            WIFEDIVE_SETUP_FAILED,
            "The daemon did not confirm whether it applied wifedive setup.",
        ));
    }
    if o.code == 0
        && o.json()["results"]
            .as_array()
            .is_some_and(|steps| steps.iter().filter(|step| step["instance"] == WIFEDIVE).all(|step| step["ok"] == true))
    {
        return Ok(());
    }
    Err(Problem::new("UNAVAILABLE", WIFEDIVE_SETUP_FAILED, "Could not apply the wifedive setup to the running daemon."))
}

/// Shows the droid once its instance has settled: after a config change,
/// which restarts it, the new one answers. `poll` as in [`ensure`].
pub fn show_droid_when_up(portos: &dyn Portos, poll: Duration) -> Result<(), Problem> {
    let _ = wait(DROID_WAIT, poll, || Ok(instance(portos, INSTANCE).ok().flatten().filter(|i| i["status"] != "starting").map(|_| ())));
    droid_message(portos, "show-avatar")
}

/// Sends one of the droid's Port OS Desktop messages (`show-avatar`,
/// `sign-in`, `close-avatar`) through the local API.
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
mod tests;
