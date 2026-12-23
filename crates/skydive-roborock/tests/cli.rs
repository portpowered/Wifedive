//! The robot CLI's exit codes, `check`, `--config` and `--log json` (Skydive part 2, F3): the
//! binary run with temporary files only. Every run here stops before anything leaves this computer
//! (an expired token, a bad ID, a bad file) or uses the simulated robot.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::{Value, json};
use skydive_roborock::exit;

const RUN_LIMIT: Duration = Duration::from_secs(90);
/// In every token, so a leak is easy to find.
const SECRET: &str = "SECRETTOKENPART";
const PRINCIPAL: &str = "port1/principals/7c1d0f5e9a";
const UUID: &str = "3f2a9c4e-1b7d-4e8a-9c6f-2d5b8a1e7f30";

fn jwt(claims: &Value) -> String {
    format!("e30.{}.c2ln", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string()))
}

fn now() -> u64 {
    portos_cloud::unix_now()
}

/// A scratch folder: a Port OS home with no link, and a Codex home.
struct Scratch {
    dir: tempfile::TempDir,
}

impl Scratch {
    fn new() -> Scratch {
        let s = Scratch { dir: tempfile::tempdir().unwrap() };
        std::fs::create_dir_all(s.path("portos-home")).unwrap();
        std::fs::create_dir_all(s.path("codex")).unwrap();
        s
    }

    fn path(&self, name: &str) -> std::path::PathBuf {
        self.dir.path().join(name)
    }

    fn write(&self, name: &str, text: &str) -> String {
        let p = self.path(name);
        std::fs::write(&p, text).unwrap();
        p.to_str().unwrap().to_owned()
    }

    /// A Port OS token file whose token expires at `exp`.
    fn token(&self, exp: u64) -> String {
        self.write("token", &jwt(&json!({"sub": PRINCIPAL, "exp": exp, "pad": SECRET})))
    }

    /// Codex's auth.json with an access token expiring at `exp`.
    fn chatgpt(&self, exp: u64) {
        let auth = json!({"access_token": jwt(&json!({"exp": exp, "pad": SECRET})), "account_id": "acct-SECRETACCOUNT"});
        std::fs::write(self.path("codex").join("auth.json"), auth.to_string()).unwrap();
    }

    fn bin(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_skydive-roborock"));
        c.env_remove("SKYDIVE_STORE")
            .env_remove("SKYDIVE_ROBOROCK_PIN")
            .env_remove("SKYDIVE_ROBOROCK_PIN_FILE")
            .env("PORTOS_HOME", self.path("portos-home"))
            .env("CODEX_HOME", self.path("codex"))
            .env("RUST_LOG", "warn");
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        self.run_with(args, |_| {})
    }

    fn run_with(&self, args: &[&str], env: impl FnOnce(&mut Command)) -> Output {
        let mut c = self.bin();
        c.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        env(&mut c);
        finish(c.spawn().unwrap())
    }
}

/// Waits for `child`, killing it past [`RUN_LIMIT`]: no child outlives a test.
fn finish(mut child: Child) -> Output {
    let deadline = Instant::now() + RUN_LIMIT;
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            let _ = child.kill();
            let out = child.wait_with_output().unwrap();
            panic!("the run did not end within {RUN_LIMIT:?}: {}", String::from_utf8_lossy(&out.stderr));
        }
        std::thread::sleep(Duration::from_millis(50)); // a poll interval inside a deadline loop
    }
    child.wait_with_output().unwrap()
}

fn code(out: &Output) -> i32 {
    out.status.code().unwrap_or(-1)
}

fn text(out: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
}

/// Every stdout line as JSON (each must parse), and none carries a token, an account or an ID.
fn json_lines(out: &Output) -> Vec<Value> {
    let stdout = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<Value> = stdout
        .lines()
        .map(|l| {
            serde_json::from_str(l)
                .unwrap_or_else(|e| panic!("not a JSON line: {l:?} ({e}); stderr: {}", String::from_utf8_lossy(&out.stderr)))
        })
        .collect();
    assert!(!lines.is_empty(), "no JSON lines; stderr: {}", String::from_utf8_lossy(&out.stderr));
    let principal_id = PRINCIPAL.rsplit('/').next().unwrap();
    for secret in [SECRET, "SECRETACCOUNT", "e30.", PRINCIPAL, principal_id, UUID, "NOTANIDATALL"] {
        assert!(!stdout.contains(secret), "{secret} in the log:\n{stdout}");
    }
    lines
}

fn endpoint() -> String {
    format!("{PRINCIPAL}/endpoints/{UUID}")
}

/// Review focus 5: an expired injected token at start: `check` says so, exits not signed in, and
/// runs nothing after it (so nothing is sent anywhere).
#[test]
fn check_reports_an_expired_token_and_exits_not_signed_in() {
    let s = Scratch::new();
    s.chatgpt(now() + 3600);
    let token = s.token(now() - 10);
    let out = s.run(&["check", "--portos-token-file", &token, "--endpoint", &endpoint()]);
    let t = text(&out);
    assert_eq!(code(&out), i32::from(exit::NOT_SIGNED_IN), "{t}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let first = stdout.lines().next().unwrap_or_default();
    assert!(first.starts_with("Port OS sign-in") && first.contains("FAILED") && first.contains("expired"), "{t}");
    assert_eq!(stdout.lines().filter(|l| l.contains("not run")).count(), 5, "{t}");
    assert!(t.contains("portos cloud token --export"), "it says what to do: {t}");

    let out = s.run(&["check", "--log", "json", "--portos-token-file", &token, "--endpoint", &endpoint()]);
    assert_eq!(code(&out), i32::from(exit::NOT_SIGNED_IN), "{}", text(&out));
    let lines = json_lines(&out);
    let rungs: Vec<&Value> = lines.iter().filter(|l| l["event"] == "check").collect();
    assert_eq!(rungs.len(), 6, "{lines:#?}");
    assert_eq!((rungs[0]["state"].as_str(), rungs[0]["error"]["reason"].as_str()), (Some("failed"), Some("TOKEN_EXPIRED")));
    let last = lines.last().unwrap();
    assert_eq!((last["event"].as_str(), last["exit"].as_u64()), (Some("exit"), Some(u64::from(exit::NOT_SIGNED_IN))));
    assert_eq!(last["error"]["type"], "DENIED");
}

/// Review focus 5: the run exits with the not-signed-in code before a session opens or anything is
/// sent; nothing loops.
#[test]
fn a_run_with_an_expired_token_exits_not_signed_in_before_anything_starts() {
    let s = Scratch::new();
    let token = s.token(now() - 10);
    let store = s.path("store");
    let started = Instant::now();
    let args = ["--robot", "portos", "--endpoint", &endpoint(), "--portos-token-file", &token, "--no-agent", "--log", "json"];
    let out = s.run(&[&args[..], &["--store", store.to_str().unwrap(), "--session", "t", "--new"]].concat());
    assert_eq!(code(&out), i32::from(exit::NOT_SIGNED_IN), "{}", text(&out));
    assert!(started.elapsed() < Duration::from_secs(20), "it ends at once: {:?}", started.elapsed());
    let lines = json_lines(&out);
    assert_eq!(lines.last().unwrap()["error"]["reason"], "TOKEN_EXPIRED");
    assert!(!store.join("t").exists(), "no session was opened");
}

/// AZ-3: a token still valid, but too close to its end for the run's token watch to let it go on,
/// is refused at start the same way, saying why, instead of opening the camera only to close it.
#[test]
fn a_run_on_a_token_about_to_expire_is_refused_before_anything_starts() {
    let s = Scratch::new();
    // Past Port OS's own 60 s margin (so the token is still sent), inside the run's 90 s.
    let token = s.token(now() + 80);
    let store = s.path("store");
    let args = ["--robot", "portos", "--endpoint", &endpoint(), "--portos-token-file", &token, "--no-agent", "--log", "json"];
    let out = s.run(&[&args[..], &["--store", store.to_str().unwrap(), "--session", "t", "--new"]].concat());
    assert_eq!(code(&out), i32::from(exit::NOT_SIGNED_IN), "{}", text(&out));
    let lines = json_lines(&out);
    let last = lines.last().unwrap();
    assert_eq!(last["error"]["reason"], "TOKEN_EXPIRED");
    assert!(last["error"]["message"].as_str().unwrap().contains("too soon for a run"), "{last}");
    assert!(!store.join("t").exists(), "no session was opened");
}

/// `idle`, an attended container's first process: on Linux a `SIGTERM` ends it at once with 0 (not
/// being PID 1 here, it passes the stop to nobody); elsewhere it is refused as a usage error.
#[test]
fn idle_ends_on_sigterm_and_is_linux_only() {
    let s = Scratch::new();
    if !cfg!(target_os = "linux") {
        let out = s.run(&["idle"]);
        assert_eq!(code(&out), i32::from(exit::USAGE), "{}", text(&out));
        assert!(text(&out).contains("Linux container"), "{}", text(&out));
        return;
    }
    let mut c = s.bin();
    c.arg("idle").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = c.spawn().unwrap();
    let stderr = child.stderr.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        use std::io::BufRead as _;
        for line in std::io::BufReader::new(stderr).lines().map_while(Result::ok) {
            let _ = tx.send(line);
        }
    });
    let waiting = rx.recv_timeout(RUN_LIMIT).unwrap_or_else(|_| {
        let _ = child.kill();
        panic!("idle never said it was waiting")
    });
    assert!(waiting.contains("not the container's first process"), "{waiting}");
    let killed = Command::new("kill").args(["-TERM", &child.id().to_string()]).status().unwrap();
    assert!(killed.success());
    let out = finish(child);
    assert_eq!(code(&out), 0, "{}", text(&out));
    reader.join().unwrap();
    assert!(rx.try_iter().any(|l| l == "idle: stopped"), "it said it stopped");
}

/// An expired ChatGPT sign-in ends an agent run before the robot starts, with the same code.
#[test]
fn an_expired_chatgpt_sign_in_exits_not_signed_in() {
    let s = Scratch::new();
    s.chatgpt(now() - 10);
    let out = s.run(&["--robot", "sim", "--owner-mic", "off", "--seconds", "5"]);
    let t = text(&out);
    assert_eq!(code(&out), i32::from(exit::NOT_SIGNED_IN), "{t}");
    assert!(t.contains("ChatGPT sign-in has expired") && !t.contains("starting the simulated robot"), "{t}");
}

/// JSON lines parse and carry no token or ID, also when an error message would name the ID.
#[test]
fn json_logs_carry_no_token_or_id() {
    let s = Scratch::new();
    s.chatgpt(now() + 3600);
    let token = s.token(now() + 3600);
    // A malformed endpoint ID: its error names it, and the log must not.
    let out = s.run(&["check", "--log", "json", "--portos-token-file", &token, "--endpoint", "me/ep/NOTANIDATALL"]);
    assert_eq!(code(&out), i32::from(exit::USAGE), "{}", text(&out));
    let lines = json_lines(&out);
    assert!(lines.iter().any(|l| l["rung"] == "Port OS sign-in" && l["state"] == "ok"), "{lines:#?}");
    assert!(lines.iter().any(|l| l["rung"] == "ChatGPT sign-in" && l["state"] == "ok"), "{lines:#?}");
    let last = lines.last().unwrap();
    assert!(last["error"]["message"].as_str().unwrap().contains("[redacted]"), "{last}");

    // A whole simulated run in JSON: states, the summary, and nothing but JSON on stdout.
    let out = s.run(&["--robot", "sim", "--no-agent", "--seconds", "2", "--log", "json"]);
    assert!(out.status.success(), "{}", text(&out));
    let lines = json_lines(&out);
    assert!(lines.iter().any(|l| l["event"] == "state"), "{lines:#?}");
    assert!(lines.iter().any(|l| l["event"] == "summary" && l["moves"].is_u64()), "{lines:#?}");
    assert!(lines.iter().all(|l| l["t_ms"].is_u64() && l["level"].is_string()), "{lines:#?}");
}

fn write_config(s: &Scratch, body: &str) -> String {
    s.write("robot.toml", body)
}

fn runs(store: &Path, name: &str) -> Option<u64> {
    let meta: Value = serde_json::from_str(&std::fs::read_to_string(store.join(name).join("session.json")).ok()?).ok()?;
    meta["runs"].as_u64()
}

/// `--config` values apply, and flags win over them.
#[test]
fn config_values_apply_and_flags_override() {
    let s = Scratch::new();
    let config =
        write_config(&s, "robot = \"sim\"\nsession = \"from-config\"\nstore = \"store\"\n\n[steps]\ndrive_m = 0.5\nturn_deg = 45\n");
    let store = s.path("store");
    let out = s.run(&["--config", &config, "--no-agent", "--seconds", "2"]);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(runs(&store, "from-config"), Some(1), "the session and the store (relative to the file) come from it: {}", text(&out));

    let out = s.run(&["--config", &config, "--no-agent", "--seconds", "2", "--session", "flagged"]);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(runs(&store, "flagged"), Some(1), "the flag wins");
    assert_eq!(runs(&store, "from-config"), Some(1), "the file's session was not used");

    let bad = write_config(&s, "robot = \"sim\"\nendpont = \"me/ep/NOTANIDATALL\"\n");
    let out = s.run(&["--config", &bad, "--no-agent", "--log", "json"]);
    assert_eq!(code(&out), i32::from(exit::INVALID_CONFIG), "{}", text(&out));
    let lines = json_lines(&out);
    assert_eq!(lines.last().unwrap()["error"]["reason"], "CONFIG_INVALID");
    let out = s.run(&["--config", &s.path("missing.toml").to_string_lossy(), "--no-agent"]);
    assert_eq!(code(&out), i32::from(exit::INVALID_CONFIG), "{}", text(&out));
}

/// `--stationary` on the simulator: the camera only. The run ends 0 and says it is stationary, and
/// every scripted move and sound is refused; `stationary = true` in `--config` does the same, and
/// `measure`, which drives, is refused before anything starts.
#[test]
fn a_stationary_run_opens_the_camera_only_and_refuses_scripted_moves() {
    let s = Scratch::new();
    // `home` ends a script run, so the wait lets the refused moves reach the timeline first.
    let script = s.write("moves.txt", "click forward\nline F0.3 L90\nclick happy\nwait 500\nhome\n");
    let record = s.path("record");
    let args =
        ["--robot", "sim", "--stationary", "--no-agent", "--seconds", "2", "--script", &script, "--record", record.to_str().unwrap()];
    let out = s.run(&args);
    let t = text(&out);
    assert!(out.status.success(), "{t}");
    assert!(t.contains("stationary run"), "the run says it is stationary: {t}");
    assert!(t.contains("(0 carried out)"), "no move was carried out: {t}");
    let rows: Vec<Value> =
        std::fs::read_to_string(record.join("timeline.jsonl")).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let kind = |k: &str| rows.iter().filter(|r| r["kind"] == k).collect::<Vec<_>>();
    let moves = kind("move");
    assert!(!moves.is_empty(), "the scripted moves were tried: {rows:#?}");
    for m in &moves {
        assert!(m["ok"] == false && m["error"] == "stationary run: moves and sounds are off", "refused as stationary: {m}");
    }
    assert!(kind("sound").iter().all(|r| r["ok"] == false) && !kind("sound").is_empty(), "the sound was refused: {rows:#?}");
    assert!(kind("session").iter().any(|r| r["what"].as_str().is_some_and(|w| w.contains("remote control not started"))), "{rows:#?}");

    let config = write_config(&s, "robot = \"sim\"\nstationary = true\n");
    let out = s.run(&["--config", &config, "--no-agent", "--seconds", "2", "--script", &script]);
    assert!(out.status.success() && text(&out).contains("stationary run"), "the file's key: {}", text(&out));

    let out = s.run(&["--config", &config, "measure", "start"]);
    assert_eq!(code(&out), i32::from(exit::USAGE), "{}", text(&out));
    assert!(text(&out).contains("stationary"), "{}", text(&out));
}

/// The PIN comes only from a file: the old variable holding it is refused, and a PIN file that
/// cannot be read is a config error, before any sign-in or robot.
#[test]
fn the_pin_comes_from_a_file_only() {
    let s = Scratch::new();
    let token = s.token(now() + 3600);
    let args = ["--robot", "portos", "--endpoint", &endpoint(), "--portos-token-file", &token, "--no-agent"];
    let out = s.run_with(&args, |c| {
        c.env("SKYDIVE_ROBOROCK_PIN", "1234");
    });
    assert_eq!(code(&out), i32::from(exit::USAGE), "{}", text(&out));
    assert!(text(&out).contains("SKYDIVE_ROBOROCK_PIN_FILE"), "{}", text(&out));

    let missing = s.path("no-pin");
    let out = s.run_with(&args, |c| {
        c.env("SKYDIVE_ROBOROCK_PIN_FILE", &missing);
    });
    assert_eq!(code(&out), i32::from(exit::INVALID_CONFIG), "{}", text(&out));
    assert!(!text(&out).contains("1234"));
}

/// No link in the Port OS home: not signed in, offline.
#[test]
fn no_link_is_not_signed_in() {
    let s = Scratch::new();
    let out = s.run(&["--robot", "portos", "--endpoint", &endpoint(), "--no-agent"]);
    assert_eq!(code(&out), i32::from(exit::NOT_SIGNED_IN), "{}", text(&out));
    assert!(text(&out).contains("portos cloud link"), "{}", text(&out));
}

/// A stop (here `--seconds 0`) before the first camera picture is a stop, not a robot fault.
#[test]
fn a_stop_before_the_first_picture_exits_zero() {
    let s = Scratch::new();
    let out = s.run(&["--robot", "sim", "--no-agent", "--seconds", "0"]);
    assert_eq!(code(&out), i32::from(exit::CALL_ENDED), "{}", text(&out));
}

/// A PIN in the file is kept out of the log however short, while numbers stay numbers.
#[test]
fn a_short_pin_is_redacted_from_json_lines() {
    let s = Scratch::new();
    let pin = s.write("pin", "4821\n");
    // A token file that is not there, in a folder named like the PIN: the sign-in error names the
    // path, and only the PIN rule can take the PIN out of it.
    let token = s.path("4821").join("token");
    let args =
        ["--robot", "portos", "--endpoint", &endpoint(), "--portos-token-file", token.to_str().unwrap(), "--no-agent", "--log", "json"];
    let out = s.run_with(&args, |c| {
        c.env("SKYDIVE_ROBOROCK_PIN_FILE", &pin);
    });
    assert_eq!(code(&out), i32::from(exit::NOT_SIGNED_IN), "{}", text(&out));
    let lines = json_lines(&out);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(!stdout.contains("4821"), "{stdout}");
    let message = lines.last().unwrap()["error"]["message"].as_str().unwrap().to_owned();
    assert!(message.contains("[redacted]") && message.contains("token"), "{message}");
}
