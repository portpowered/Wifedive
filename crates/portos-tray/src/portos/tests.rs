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
        let Some((_, queue)) = answers.iter_mut().find(|(c, _)| line.contains(c)) else {
            return if line.contains("wifedive setup-bundled") {
                Ok(out(0, r#"{"configured": false, "changed": false, "defaultVoice": false}"#))
            } else {
                Err(io::Error::other(format!("unexpected {line}")))
            };
        };
        let answer = if queue.len() > 1 { queue.pop_front() } else { queue.front().cloned() };
        answer.ok_or_else(|| io::Error::other("no answer"))
    }

    fn start_daemon(&self) -> io::Result<()> {
        *self.starts.borrow_mut() += 1;
        if self.start_fails { Err(io::Error::other("no portosw")) } else { Ok(()) }
    }
}

const READY: &str = r#"{"starting": false, "daemon": true}"#;
const WITH_DROID: &str = r#"{"instances": [{"id": "agent", "plugin": "agent", "status": "ready"}]}"#;
const WITH_WIFEDIVE: &str = r#"{"instances":[{"id":"wifedive","plugin":"wifedive","version":"0.1.1","status":"ready"}]}"#;

#[test]
fn provisioning_without_a_cli_result_has_an_unknown_outcome() {
    let fake = Fake::default().on("status", vec![out(NO_DAEMON, "")]);
    let report = ensure_with_provisioning(&fake, Duration::ZERO, &mut |_| {}, || Ok(out(EXIT_OUTCOME_UNKNOWN, "")));
    let problem = report.problem.unwrap();
    assert_eq!((problem.kind, problem.reason), ("OUTCOME_UNKNOWN", WIFEDIVE_SETUP_FAILED));
    assert_eq!(*fake.starts.borrow(), 0);
}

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
fn a_running_foreign_plugin_is_not_a_ready_droid() {
    let foreign = r#"{"instances":[{"id":"agent","plugin":"lamp","status":"ready"}]}"#;
    let fake = Fake::default().on("status", vec![out(0, READY)]).on("instances list", vec![out(0, foreign)]);
    let problem = ensure(&fake, Duration::ZERO).problem.unwrap();
    assert_eq!((problem.kind, problem.reason), ("INVALID_CONFIG", "DROID_SETUP_FAILED"));
    assert_eq!(fake.called("agent setup"), 0);
}

#[test]
fn a_failed_wifedive_apply_result_stops_setup_even_with_exit_zero() {
    let both_ready = WITH_WIFEDIVE.replace(r#""instances":["#, r#""instances":[{"id":"agent","plugin":"agent","status":"ready"},"#);
    let fake = Fake::default()
        .on("status", vec![out(0, READY)])
        .on("wifedive setup-bundled", vec![out(0, r#"{"configured":true,"changed":true,"defaultVoice":false,"version":"0.1.1"}"#)])
        .on("instances list", vec![out(0, &both_ready)])
        .on("config apply", vec![out(0, r#"{"results": [{"instance":"wifedive","action":"replace","ok":false}]}"#)]);
    let report = ensure(&fake, Duration::ZERO);
    let problem = report.problem.unwrap();
    assert_eq!(problem.reason, WIFEDIVE_SETUP_FAILED);
    assert_eq!(problem.message, "Could not apply the wifedive setup to the running daemon.");
    assert_eq!(fake.called("agent setup"), 0);
}

#[test]
fn a_retry_applies_the_saved_pin_when_only_the_old_worker_is_ready() {
    let old = WITH_WIFEDIVE.replace("0.1.1", "0.1.0");
    let new = WITH_WIFEDIVE.replace(r#""instances":["#, r#""instances":[{"id":"agent","plugin":"agent","status":"ready"},"#);
    let fake = Fake::default()
        .on("status", vec![out(0, READY)])
        .on("wifedive setup-bundled", vec![out(0, r#"{"configured":true,"changed":false,"defaultVoice":false,"version":"0.1.1"}"#)])
        .on("instances list", vec![out(0, &old), out(0, &new)])
        .on("config apply", vec![out(0, r#"{"results":[{"instance":"wifedive","action":"replace","ok":true}]}"#)]);
    assert!(ensure(&fake, Duration::ZERO).problem.is_none());
    assert_eq!(fake.called("config apply"), 1);
}

#[test]
fn an_unconfirmed_wifedive_apply_has_unknown_outcome() {
    let fake = Fake::default().on("config apply", vec![out(i32::from(OUTCOME_UNKNOWN), "")]);
    let problem = apply_wifedive(&fake).unwrap_err();
    assert_eq!((problem.kind, problem.reason), ("OUTCOME_UNKNOWN", WIFEDIVE_SETUP_FAILED));
}

#[test]
fn no_daemon_starts_one_and_waits_for_it() {
    let fake = Fake::default().on("status", vec![out(4, ""), out(4, ""), out(0, r#"{"starting": true}"#), out(0, READY)]).on(
        "instances list",
        vec![out(0, r#"{"instances": [{"id": "agent", "plugin": "agent", "status": "starting"}]}"#), out(0, WITH_DROID)],
    );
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
fn first_run_selects_the_provider_before_creating_the_droid() {
    for (voice, bundled, expected) in [
        (FirstVoice::Grok, false, "--json agent setup --grok-default"),
        (FirstVoice::Grok, true, "--json agent setup --grok-default"),
        (FirstVoice::ChatGpt, false, "--json agent setup"),
        (FirstVoice::ChatGpt, true, "--json agent setup --wifedive-default"),
    ] {
        let (provision, mut instances) = if bundled {
            (
                r#"{"configured":true,"changed":false,"defaultVoice":true,"version":"0.1.1"}"#,
                vec![out(0, WITH_WIFEDIVE), out(0, WITH_WIFEDIVE), out(0, WITH_WIFEDIVE)],
            )
        } else {
            (r#"{"configured":false}"#, vec![out(0, r#"{"instances":[]}"#)])
        };
        instances.push(out(0, WITH_DROID));
        let fake = Fake::default().on("status", vec![out(0, READY)]).on("instances list", instances).on("agent setup", vec![out(69, "{}")]);
        let report = ensure_for_voice(&fake, Duration::ZERO, &mut |_| {}, || Ok(out(0, provision)), voice);
        assert_eq!(report.problem, None);
        assert_eq!(report.droid, Some("created"));
        let calls = fake.calls.borrow();
        let setup: Vec<_> = calls.iter().filter(|c| c.contains("agent setup")).map(String::as_str).collect();
        assert_eq!(setup, [expected]);
    }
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
    droid_message(&fake, "sign-in").unwrap();
    assert_eq!(fake.calls.borrow()[1], "--no-ephemeral --json devices control agent/assistant assistant-session sign-in");
    let fake = Fake::default().on("devices control", vec![out(1, "")]);
    assert_eq!(droid_message(&fake, "show-avatar").unwrap_err().reason, "DROID_UNREACHABLE");
}

/// A stand-in `portos` that prints and exits, or never exits in time.
fn shell(script: &str) -> (Cli, Vec<String>) {
    let (exe, flag) = if cfg!(windows) { ("powershell.exe", "-Command") } else { ("sh", "-c") };
    let cli = Cli { exe: exe.into(), home_arg: None, home: PathBuf::new() };
    let args = if cfg!(windows) {
        vec!["-NoProfile".to_owned(), flag.to_owned(), script.to_owned()]
    } else {
        vec![flag.to_owned(), script.to_owned()]
    };
    (cli, args)
}

#[test]
fn a_bounded_run_answers_like_run_and_stops_a_child_that_hangs() {
    let (cli, args) = shell("echo printed; exit 3");
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let o = cli.run_within(&args, Duration::from_secs(60)).unwrap();
    assert_eq!((o.code, o.stdout.trim()), (3, "printed"));
    // The stand-in for a hung `portos wifedive timeline`.
    let (cli, args) = shell(if cfg!(windows) { "Start-Sleep -Seconds 600" } else { "exec sleep 600" });
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let started = Instant::now();
    let e = cli.run_within(&args, Duration::from_millis(300)).unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::TimedOut);
    assert!(started.elapsed() < Duration::from_secs(30), "stopped, not waited out: {:?}", started.elapsed());
}
