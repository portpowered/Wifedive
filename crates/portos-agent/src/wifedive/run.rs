//! The `portos` commands the call link runs: one `devices control` per
//! message, and `events --type attributes` for the route's attributes. Each
//! is a child of the worker, killed when its handle is dropped, and on
//! Windows also in a job that ends it when the worker ends, killed outright
//! included. `--no-ephemeral`: a call lives in the daemon, so a command
//! never starts a runtime of its own.

use std::io;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use portos_jsonrpc::{RpcError, error_codes};
use serde_json::Value;
use tokio::io::AsyncWriteExt as _;
use tokio::process::{Child, Command};

use super::{CALL_FAILED, OUTCOME_UNKNOWN, REFUSED, UNREACHABLE};
use crate::settings::typed;

/// The route the messages go to: the wifedive plugin's one route, by its
/// native ID, and its capability.
const TARGET: &str = "wifedive";
const CAPABILITY: &str = "wifedive";
/// How much of what `portos` said goes into an error's message.
const MAX_SAID: usize = 300;
/// `portos` exit codes (`crates/portos/src/exit.rs`, `docs/guides/cli.md`).
const EXIT_NO_DAEMON: i32 = 4;
const EXIT_OUTCOME_UNKNOWN: i32 = 6;
const EXIT_TARGET: i32 = 7;
/// With this set to `json`, a failing `portos` adds its typed error as a line of JSON to its
/// stderr (`crates/portos/src/exit.rs`).
pub const ERROR_FORMAT_ENV: &str = "PORTOS_ERROR_FORMAT";
/// The dispatch's own timeout is this much shorter than the command's, so
/// the daemon answers before the command is killed.
const MARGIN: Duration = Duration::from_secs(2);

/// The `portos` the droid runs (`portos_path`), for its Port OS home.
#[derive(Clone)]
pub struct Portos {
    exe: PathBuf,
    home: PathBuf,
    job: Arc<Job>,
}

impl Portos {
    #[must_use]
    pub fn new(exe: PathBuf, home: PathBuf) -> Portos {
        Portos { exe, home, job: Arc::new(Job::new()) }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(&self.exe);
        cmd.arg("--home").arg(&self.home).args(["--no-ephemeral", "--json"]).args(args).stdin(Stdio::null()).kill_on_drop(true);
        // A failure also says its typed reason, on a line of its own (`docs/guides/cli.md`).
        cmd.env(ERROR_FORMAT_ENV, "json");
        #[cfg(windows)]
        {
            /// `CREATE_NO_WINDOW`.
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        cmd
    }

    fn spawn(&self, mut cmd: Command) -> io::Result<Child> {
        let child = cmd.spawn()?;
        self.job.adopt(&child);
        Ok(child)
    }

    /// Sends `message` with `body` to the wifedive route, as `portos devices
    /// control wifedive wifedive <message>` does, within `within`; its
    /// dispatch result (the route's answer is in `response.body`). The body goes
    /// on the command's standard input (`--body-file -`), never on its
    /// command line, which process listings and audit logs show: it can be
    /// what the user typed.
    pub async fn dispatch(&self, message: &str, body: &Value, within: Duration) -> Result<Value, RpcError> {
        let ms = within.saturating_sub(MARGIN).as_millis().to_string();
        let mut cmd = self.command(&["devices", "control", TARGET, CAPABILITY, message, "--body-file", "-", "--timeout-ms", &ms]);
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = self.spawn(cmd).map_err(|e| {
            typed(error_codes::UNAVAILABLE, UNREACHABLE, format!("the droid can't reach wifedive: cannot run {}: {e}", self.exe.display()))
        })?;
        let stdin = child.stdin.take();
        let body = body.to_string();
        let run = async move {
            if let Some(mut stdin) = stdin {
                // A command that stopped reading says why on its exit.
                let _ = stdin.write_all(body.as_bytes()).await;
            }
            child.wait_with_output().await
        };
        // Past `within` the command is dropped, which kills it: it may have
        // reached the route.
        match tokio::time::timeout(within, run).await {
            Ok(Ok(out)) => answer(out.status.code(), &out.stdout, &out.stderr),
            Ok(Err(e)) => Err(unknown(&format!("its answer was lost: {e}"))),
            Err(_) => Err(unknown(&format!("it did not answer within {} s", within.as_secs()))),
        }
    }

    /// Starts `portos events --type attributes --type instance`: one JSON event per line on
    /// its stdout until the daemon stops or it is dropped.
    pub fn attribute_events(&self) -> io::Result<Child> {
        let mut cmd = self.command(&["events", "--type", "attributes", "--type", "instance"]);
        cmd.stdout(Stdio::piped()).stderr(Stdio::null());
        self.spawn(cmd)
    }
}

fn unknown(why: &str) -> RpcError {
    typed(
        error_codes::OUTCOME_UNKNOWN,
        OUTCOME_UNKNOWN,
        format!("wifedive may or may not have taken the command: {why}; check it with `portos wifedive status`"),
    )
}

/// What a failed `portos` said on stderr: its `error: ` line for people, cut short, and the typed
/// error of its machine-readable line (`{"error": {...}, "exit": N}`), when it gave one.
#[derive(Debug, Default, PartialEq)]
pub struct Said {
    pub words: String,
    pub reason: Option<String>,
    pub status: Option<u64>,
}

/// Reads what a failed `portos` wrote to `stderr`.
#[must_use]
pub fn said(stderr: &[u8]) -> Said {
    let stderr = String::from_utf8_lossy(stderr);
    let lines: Vec<&str> = stderr.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let typed = lines.iter().rev().find_map(|l| serde_json::from_str::<Value>(l).ok().filter(|v| v["error"].is_object()));
    let words = lines.iter().rev().find(|l| l.starts_with("error: ")).or_else(|| lines.iter().rev().find(|l| !l.starts_with('{')));
    let words = words.map_or("no reason given", |l| l.strip_prefix("error: ").unwrap_or(l));
    let error = typed.as_ref().map(|v| &v["error"]);
    Said {
        words: words.chars().take(MAX_SAID).collect(),
        reason: error.and_then(|e| e["reason"].as_str()).map(str::to_owned),
        status: error.and_then(|e| e["status"].as_u64()),
    }
}

/// What a `devices control` command's exit `code`, `stdout` and `stderr`
/// mean: its dispatch result, or a typed error with what `portos` said.
/// Its exit codes are the CLI's (`docs/guides/cli.md`); a failure the person
/// can act on has its own card, chosen by its typed reason (Wifedive CX §5).
fn answer(code: Option<i32>, stdout: &[u8], stderr: &[u8]) -> Result<Value, RpcError> {
    let Said { words: said, reason, status } = said(stderr);
    let card = |unknown| super::cards::card_for(reason.as_deref().unwrap_or(""), status, unknown);
    match code {
        Some(0) => serde_json::from_slice(stdout).map_err(|_| unknown("its answer was not understood")),
        // No daemon (`--no-ephemeral`).
        Some(EXIT_NO_DAEMON) => Err(typed(error_codes::UNAVAILABLE, UNREACHABLE, format!("the droid can't reach wifedive: {said}"))),
        Some(EXIT_OUTCOME_UNKNOWN) => Err(match card(true) {
            Some((code, card)) => typed(code, card, said),
            None => unknown(&said),
        }),
        // A call is already running, or no wifedive instance runs.
        Some(EXIT_TARGET) => Err(typed(error_codes::CONFLICT, REFUSED, format!("wifedive refused: {said}"))),
        // Killed: it may have reached the route.
        None => Err(unknown("it was stopped")),
        // The computer went to sleep (the person did it): no card, the droid sleeps.
        Some(_) if reason.as_deref().is_some_and(super::cards::is_quiet) => {
            Err(typed(error_codes::UNAVAILABLE, super::cards::SUSPENDED, said))
        }
        Some(_) => Err(match card(false) {
            Some((code, card)) => typed(code, card, said),
            None => typed(error_codes::UNAVAILABLE, CALL_FAILED, format!("the wifedive call failed: {said}")),
        }),
    }
}
/// The worker's job for its `portos` commands (Windows): they end with it.
/// Elsewhere, and where the job cannot be made, each command is still
/// killed when its handle is dropped.
struct Job {
    #[cfg(windows)]
    job: Option<portos_windows_desktop::ChildJob>,
}

impl Job {
    fn new() -> Job {
        #[cfg(windows)]
        {
            let job = portos_windows_desktop::ChildJob::new()
                .inspect_err(|e| eprintln!("agent: [wifedive] no job for the commands ({e}); they are killed when dropped"))
                .ok();
            Job { job }
        }
        #[cfg(not(windows))]
        Job {}
    }

    #[cfg_attr(not(windows), allow(clippy::unused_self))] // the job object is Windows-only
    fn adopt(&self, child: &Child) {
        #[cfg(windows)]
        if let (Some(job), Some(process)) = (&self.job, child.raw_handle())
            && let Err(e) = job.adopt(process)
        {
            eprintln!("agent: [wifedive] a command is not in the job: {e}");
        }
        #[cfg(not(windows))]
        let _ = child;
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn reason(e: &RpcError) -> (i64, String) {
        (e.code, e.data.as_ref().unwrap()["reason"].as_str().unwrap().to_owned())
    }

    #[test]
    fn exit_codes_become_typed_errors_with_what_portos_said() {
        let ok = answer(Some(0), br#"{"outcome": "completed"}"#, b"").unwrap();
        assert_eq!(ok["outcome"], "completed");
        let e = answer(Some(7), b"", b"Waiting\nerror: the call is already running\n").unwrap_err();
        assert_eq!(reason(&e), (error_codes::CONFLICT, REFUSED.to_owned()));
        assert_eq!(e.message, "wifedive refused: the call is already running");
        let e = answer(Some(4), b"", b"error: no daemon").unwrap_err();
        assert_eq!(reason(&e), (error_codes::UNAVAILABLE, UNREACHABLE.to_owned()));
        let e = answer(Some(1), b"", b"error: the computer is locked").unwrap_err();
        assert_eq!(reason(&e), (error_codes::UNAVAILABLE, CALL_FAILED.to_owned()));
        assert!(e.message.ends_with("the computer is locked"), "{}", e.message);
        // A failure the person can act on has its own card, by its typed reason, not its words.
        let stderr = b"error: this account can't use Skydive: HTTP 403\n{\"error\":{\"code\":-32003,\"type\":\"DENIED\",\"reason\":\"SKYDIVE_NO_ACCESS\",\"status\":403,\"message\":\"x\"},\"exit\":8}\n";
        let e = answer(Some(8), b"", stderr).unwrap_err();
        assert_eq!(reason(&e), (error_codes::DENIED, super::super::cards::NO_ACCESS.to_owned()));
        assert_eq!(e.message, "this account can't use Skydive: HTTP 403");
        let e = answer(Some(8), b"", b"error: this account can't use Skydive: HTTP 403\n").unwrap_err();
        assert_eq!(reason(&e).1, CALL_FAILED, "words alone name no card");
    }

    /// A `say` waiting for a call the computer's sleep ended: its own quiet reason, never the
    /// generic `WIFEDIVE_CALL_FAILED` card.
    #[test]
    fn a_call_ended_by_sleep_is_quiet() {
        let stderr = b"error: the call ended: the computer went to sleep; start a new call\n{\"error\":{\"code\":-32001,\"type\":\"UNAVAILABLE\",\"reason\":\"SKYDIVE_SUSPENDED\",\"message\":\"x\"},\"exit\":1}\n";
        let e = answer(Some(1), b"", stderr).unwrap_err();
        assert_eq!(reason(&e), (error_codes::UNAVAILABLE, super::super::cards::SUSPENDED.to_owned()));
        assert!(super::super::cards::is_quiet(&reason(&e).1));
    }

    /// A 503 to the offer: busy, and maybe started, so its card keeps `OUTCOME_UNKNOWN` (CX B4).
    #[test]
    fn a_busy_server_that_may_have_started_the_call_is_still_outcome_unknown() {
        let stderr = br#"error: the offer's outcome is unknown: HTTP 503
{"error":{"code":-32010,"type":"OUTCOME_UNKNOWN","reason":"OFFER_OUTCOME_UNKNOWN","status":503,"message":"x"},"exit":6}"#;
        let e = answer(Some(6), b"", stderr).unwrap_err();
        assert_eq!(reason(&e), (error_codes::OUTCOME_UNKNOWN, super::super::cards::BUSY_UNSURE.to_owned()));
    }

    #[test]
    fn the_typed_line_is_read_and_never_shown() {
        let s = said(b"Waiting\nerror: refused\n{\"error\":{\"reason\":\"SKYDIVE_BUSY\",\"status\":429},\"exit\":1}\n");
        assert_eq!(s, Said { words: "refused".into(), reason: Some("SKYDIVE_BUSY".into()), status: Some(429) });
        assert_eq!(said(b"").words, "no reason given");
        assert_eq!(said(b"plain words\n").words, "plain words");
    }

    /// Whatever may have reached the route is `OUTCOME_UNKNOWN`, never a
    /// retry-safe error.
    #[test]
    fn what_may_have_reached_the_route_is_outcome_unknown() {
        for e in [answer(Some(6), b"", b"error: x"), answer(None, b"", b""), answer(Some(0), b"not json", b"")] {
            assert_eq!(reason(&e.unwrap_err()), (error_codes::OUTCOME_UNKNOWN, OUTCOME_UNKNOWN.to_owned()));
        }
    }

    #[test]
    fn what_portos_said_is_cut_short() {
        let long = format!("error: {}", "x".repeat(2000));
        let e = answer(Some(1), b"", long.as_bytes()).unwrap_err();
        assert!(e.message.len() < 400, "{}", e.message.len());
    }

    /// A `portos` that never answers may have reached the route: past its
    /// time it is killed, and the outcome is unknown.
    #[tokio::test]
    async fn a_portos_that_never_answers_is_outcome_unknown() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("fake-portos-hang"), "").unwrap();
        let portos = Portos::new(portos_testkit::workspace_bin("portos-fake-portos"), dir.path().to_owned());
        let e = portos.dispatch("end-call", &serde_json::json!({}), Duration::from_secs(3)).await.unwrap_err();
        assert_eq!(reason(&e), (error_codes::OUTCOME_UNKNOWN, OUTCOME_UNKNOWN.to_owned()));
        assert!(e.message.contains("portos wifedive status"), "{}", e.message);
    }

    /// The command line: the droid's home, never a runtime of its own, the
    /// route, and the dispatch's own timeout inside the command's.
    #[tokio::test]
    async fn a_message_is_one_devices_control_on_the_wifedive_route() {
        let dir = tempfile::tempdir().unwrap();
        let portos = Portos::new(portos_testkit::workspace_bin("portos-fake-portos"), dir.path().to_owned());
        let answer = portos.dispatch("say", &serde_json::json!({"text": "a private note"}), Duration::from_secs(10)).await.unwrap();
        assert_eq!(answer["response"]["body"]["callState"], "idle");
        let log = std::fs::read_to_string(dir.path().join("fake-portos.log")).unwrap();
        let log: Value = serde_json::from_str(log.trim()).unwrap();
        let want = ["--no-ephemeral", "--json", "devices", "control", "wifedive", "wifedive", "say", "--body-file", "-"];
        assert_eq!(log["args"].as_array().unwrap()[..9], want);
        assert_eq!(log["args"].as_array().unwrap()[9..], ["--timeout-ms", "8000"]);
        // The text came on standard input, never on the command line.
        assert_eq!(log["body"], serde_json::json!({"text": "a private note"}));
        assert!(!log["args"].to_string().contains("private"), "{log}");
    }

    /// A `portos` that is not there never reached the route: retry-safe.
    #[tokio::test]
    async fn a_missing_portos_is_unreachable() {
        let dir = tempfile::tempdir().unwrap();
        let portos = Portos::new(dir.path().join("no-portos"), dir.path().to_owned());
        let e = portos.dispatch("get-status", &serde_json::json!({}), Duration::from_secs(5)).await.unwrap_err();
        assert_eq!(reason(&e), (error_codes::UNAVAILABLE, UNREACHABLE.to_owned()));
    }
}
