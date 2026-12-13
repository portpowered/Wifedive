//! The setup window's **Sign in to Port OS** step: linking this computer
//! to Port OS Cloud (architecture plan §8, M3/M13).
//!
//! **Sign in** runs the browser sign-in: `portos cloud link --browser`, a
//! child of the tray ([`SignIn`]). The daemon makes and keeps the sign-in's
//! DPoP key, PKCE verifier and `state`; the child listens once on
//! `127.0.0.1`, opens the browser at the daemon's authorize URL, and hands
//! the callback to the daemon, which redeems the code. The window goes on
//! by itself once `portos cloud status` says linked. Only one child runs at
//! a time, and it ends with the tray (`--exit-with-stdin`: the tray holds
//! its stdin).
//!
//! **Sign in on another device** is the device-code flow the daemon runs:
//! `portos cloud link --no-wait` prints the code and the page at once, and
//! the daemon waits for approval in the background. There is no automatic
//! switch from one to the other.
//!
//! The step is required: setup goes on to the agent only once this
//! computer is linked. The CLI and the daemon still work unlinked. Linked
//! counts as signed in, whatever the connection to the device gateway is.

use std::io::{BufRead as _, BufReader, Read as _};
use std::process::{Child, ChildStdin};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::portos::Portos;

/// What `portos` runs for **Sign in**: the browser sign-in, with the
/// daemon holding its key, that stops when its stdin (the tray) goes.
pub const SIGN_IN: &[&str] = &["--no-ephemeral", "--json", "cloud", "link", "--browser", "--exit-with-stdin"];

/// The line `portos cloud link` prints on stderr once the daemon has the
/// browser link, before the address.
const SIGN_IN_ADDRESS: &str = "To sign in to Port OS, open ";

/// The page's `cloud` state from a `cloud/status` (or `cloud/link`) answer:
/// `{state}`, where `state` is `linked` (with the `connection`), `linking`
/// (with the `mode`: `browser`, or `device` with the `code` to enter, the
/// plain sign-in `page` to show beside it; and when it expires,
/// `expiresAt`), `failed` (with the `error`, `{reason, message}`) or
/// `unlinked`. The page gets no address to open.
#[must_use]
pub fn page_state(status: &Value) -> Value {
    if status["linked"] == true {
        return json!({"state": "linked", "connection": status["connection"]});
    }
    if status["state"] == "linking" && status["mode"] == "browser" {
        return json!({"state": "linking", "mode": "browser", "expiresAt": status["expiresAt"]});
    }
    if status["state"] == "linking" {
        return json!({
            "state": "linking",
            "mode": "device",
            "code": status["userCode"],
            "page": status["verificationUri"],
            "expiresAt": status["expiresAt"],
        });
    }
    if let Some(e) = status.get("lastLinkError").filter(|e| e.is_object()) {
        let reason = e["data"]["reason"].as_str().or_else(|| e["data"]["type"].as_str()).unwrap_or_default();
        return failed(reason, e["message"].as_str().unwrap_or_default())["cloud"].take();
    }
    json!({"state": "unlinked"})
}

/// The page state (`{cloud: ...}`) for a sign-in that failed.
#[must_use]
pub fn failed(reason: &str, message: &str) -> Value {
    json!({"cloud": {"state": "failed", "error": {"reason": reason, "message": message}}})
}

fn cloud(status: &Value) -> Value {
    json!({"cloud": page_state(status)})
}

/// The step as the daemon has it (`portos cloud status`), as the page
/// state (`{cloud: ...}`, see [`page_state`]). A browser link with no
/// sign-in running in this tray (one from a tray that quit) cannot finish,
/// as nothing listens for it: it is `unlinked`, so Sign in starts again.
#[must_use]
pub fn status(portos: &dyn Portos, sign_in_running: bool) -> Value {
    let state = match portos.run(&["--no-ephemeral", "--json", "cloud", "status"]) {
        Ok(o) if o.code == 0 => cloud(&o.json()),
        Ok(o) => return failed("SIGN_IN_FAILED", &format!("`portos cloud status` failed: {}", o.message())),
        Err(e) => return failed("SIGN_IN_FAILED", &format!("cannot run portos: {e}")),
    };
    if !sign_in_running && state["cloud"]["mode"] == "browser" {
        return json!({"cloud": {"state": "unlinked"}});
    }
    state
}

/// **Sign in on another device**: starts a device-code link on the daemon
/// (`portos cloud link --no-wait`), which replaces a waiting browser link,
/// or gets the one already waiting, with its code. Nothing is opened. A
/// computer already linked is signed in (`ALREADY_LINKED`). A link that
/// could not start has its typed error, from `cloud status`.
#[must_use]
pub fn device_link(portos: &dyn Portos) -> Value {
    let o = match portos.run(&["--no-ephemeral", "--json", "cloud", "link", "--no-wait"]) {
        Ok(o) => o,
        Err(e) => return failed("SIGN_IN_FAILED", &format!("cannot run portos: {e}")),
    };
    if o.code == 0 {
        return cloud(&o.json());
    }
    ended(&o.message(), || status(portos, false))
}

/// The step after a `portos cloud link` that did not succeed, from what
/// the daemon says (its exit code alone cannot tell already linked from a
/// lost sign-in: both are 7): linked is signed in, a failure the daemon
/// recorded is its typed error (`lastLinkError`: cancelled, expired, a
/// wrong `state`, no sign-in waiting, refused), and anything else is
/// `SIGN_IN_FAILED` with what `portos` said.
fn ended(message: &str, look: impl FnOnce() -> Value) -> Value {
    let after = look();
    let state = &after["cloud"]["state"];
    if state == "linked" || state == "failed" {
        return after;
    }
    failed("SIGN_IN_FAILED", &format!("`portos cloud link` failed: {message}"))
}

/// The browser sign-in running as a child of the tray (`portos` with
/// [`SIGN_IN`]). Dropping it stops the child: it holds the child's stdin.
pub struct SignIn {
    stdin: Option<ChildStdin>,
    url: Arc<Mutex<Option<String>>>,
    running: Arc<AtomicBool>,
    stopped: Arc<AtomicBool>,
}

impl SignIn {
    /// Watches `child` (stdio piped) on a thread. `report` gets the page
    /// state twice: once the daemon has the link (`look`'s, the daemon's
    /// status), and once the child has ended (linked, or why not); never
    /// after [`SignIn::stop`].
    pub fn watch(mut child: Child, look: impl Fn() -> Value + Send + 'static, report: impl Fn(Value) + Send + 'static) -> Self {
        let stdin = child.stdin.take();
        let url = Arc::new(Mutex::new(None));
        let running = Arc::new(AtomicBool::new(true));
        let stopped = Arc::new(AtomicBool::new(false));
        let (u, r, s) = (url.clone(), running.clone(), stopped.clone());
        std::thread::spawn(move || {
            let mut last = String::new();
            if let Some(stderr) = child.stderr.take() {
                for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                    if let Some(address) = line.strip_prefix(SIGN_IN_ADDRESS) {
                        *u.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(address.trim().to_owned());
                        if !s.load(Ordering::SeqCst) {
                            report(look());
                        }
                    } else if !line.trim().is_empty() {
                        line.trim().trim_start_matches("error: ").clone_into(&mut last);
                    }
                }
            }
            let mut stdout = String::new();
            if let Some(mut out) = child.stdout.take() {
                let _ = out.read_to_string(&mut stdout);
            }
            let code = child.wait().ok().and_then(|st| st.code()).unwrap_or(-1);
            r.store(false, Ordering::SeqCst);
            if s.load(Ordering::SeqCst) {
                return;
            }
            let linked = (code == 0).then(|| serde_json::from_str::<Value>(stdout.trim()).ok()).flatten();
            report(linked.map_or_else(|| ended(&last, look), |v| cloud(&v)));
        });
        Self { stdin, url, running, stopped }
    }

    /// Whether the child still runs.
    #[must_use]
    pub fn running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// The authorize URL the child printed (the daemon's), once it has.
    #[must_use]
    pub fn url(&self) -> Option<String> {
        self.url.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// Stops the child (it ends when its stdin closes); nothing more is
    /// reported.
    pub fn stop(&mut self) {
        self.stopped.store(true, Ordering::SeqCst);
        self.stdin = None;
    }

    /// **Sign in**: stops the sign-in in `slot`, if any, then starts
    /// another with `start`, so one child runs at a time. The page asks for
    /// this only when no browser sign-in waits for it (while one does, the
    /// button opens its page again), so the one stopped is ending anyway,
    /// or was replaced by a device code.
    ///
    /// # Errors
    /// What `start` returned; `slot` is then empty.
    pub fn restart(slot: &mut Option<Self>, start: impl FnOnce() -> std::io::Result<Self>) -> std::io::Result<()> {
        *slot = None;
        *slot = Some(start()?);
        Ok(())
    }
}

impl Drop for SignIn {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::io;
    use std::path::Path;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use portos_testkit::{FakeTokenService, TestHome, workspace_bin};

    use super::*;
    use crate::portos::{Cli, Output};

    /// Answers `cloud status` and `cloud link` from fixed outputs and
    /// records the calls.
    struct Fake {
        status: Output,
        link: Output,
        calls: RefCell<Vec<String>>,
    }

    fn out(code: i32, stdout: &str, stderr: &str) -> Output {
        Output { code, stdout: stdout.into(), stderr: stderr.into() }
    }

    impl Portos for Fake {
        fn run(&self, args: &[&str]) -> io::Result<Output> {
            self.calls.borrow_mut().push(args.join(" "));
            Ok(if args.contains(&"link") { self.link.clone() } else { self.status.clone() })
        }

        fn start_daemon(&self) -> io::Result<()> {
            Ok(())
        }
    }

    fn fake(status: Output, link: Output) -> Fake {
        Fake { status, link, calls: RefCell::default() }
    }

    const DEVICE: &str = r#"{"linked":false,"state":"linking","mode":"device","userCode":"ABCD-EFGH","verificationUri":"https://port.example/device","verificationUriComplete":"https://port.example/device?user_code=ABCD-EFGH","expiresAt":1900000000}"#;
    const BROWSER: &str = r#"{"linked":false,"state":"linking","mode":"browser","authorizeUrl":"https://auth.example/oauth/authorize?x=1","expiresAt":1900000000}"#;

    fn cli(home: &Path) -> Cli {
        Cli { exe: workspace_bin("portos"), home_arg: Some(home.to_owned()), home: home.to_owned() }
    }

    /// The sign-in's child, here on a temporary runtime (no daemon runs in
    /// these tests), against the loopback token service, never Port OS
    /// Cloud. `look` says the link is waiting; every report goes to the
    /// returned channel.
    fn sign_in(home: &Path, args: &[&str]) -> (SignIn, mpsc::Receiver<Value>) {
        let child = cli(home).spawn(args).unwrap();
        let (tx, rx) = mpsc::channel();
        let look = || json!({"cloud": {"state": "linking", "mode": "browser"}});
        let report = move |v| {
            let _ = tx.send(v);
        };
        (SignIn::watch(child, look, report), rx)
    }

    fn next(rx: &mpsc::Receiver<Value>) -> Value {
        rx.recv_timeout(Duration::from_secs(30)).expect("a report from the sign-in")
    }

    fn until_ended(sign_in: &SignIn) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while sign_in.running() {
            assert!(Instant::now() < deadline, "the sign-in's child did not end");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn sign_in_starts_the_browser_link_child() {
        assert_eq!(SIGN_IN, ["--no-ephemeral", "--json", "cloud", "link", "--browser", "--exit-with-stdin"]);
        let th = TestHome::new();
        let service = FakeTokenService::start();
        service.configure(&th);
        let (sign_in, rx) = sign_in(th.path(), &SIGN_IN[1..]);
        assert_eq!(next(&rx), json!({"cloud": {"state": "linking", "mode": "browser"}}), "waiting, once the runtime has the link");
        let url = sign_in.url().unwrap();
        assert!(url.starts_with(&format!("{}/oauth/authorize?", service.url())), "{url}");
        let (status, page) = portos_testkit::sign_in_with_browser(&url).unwrap();
        assert_eq!(status, 200, "{page}");
        assert_eq!(next(&rx)["cloud"]["state"], "linked");
        until_ended(&sign_in);
    }

    #[test]
    fn browser_status_shows_waiting_and_reopen_link() {
        let state = page_state(&serde_json::from_str(BROWSER).unwrap());
        assert_eq!(state, json!({"state": "linking", "mode": "browser", "expiresAt": 1_900_000_000}), "the page gets no address");
        // A browser link no sign-in in this tray listens for cannot finish.
        let f = fake(out(0, BROWSER, ""), out(0, "", ""));
        assert_eq!(status(&f, true)["cloud"]["mode"], "browser");
        assert_eq!(status(&f, false), json!({"cloud": {"state": "unlinked"}}));
    }

    #[test]
    fn child_failure_shows_the_typed_error() {
        let denied = || failed("LINK_DENIED", "the sign-in was cancelled in the browser");
        assert_eq!(ended("the sign-in was cancelled in the browser", denied), denied(), "the daemon's lastLinkError");
        let linked = || json!({"cloud": {"state": "linked", "connection": null}});
        assert_eq!(ended("already linked", linked), linked());
        // A lost sign-in exits 7 like ALREADY_LINKED; only the daemon's
        // status says which.
        let lost = || failed("NO_PENDING_LINK", "no browser sign-in is waiting for this callback");
        assert_eq!(ended("no browser sign-in is waiting", lost), lost(), "not signed in");
        let unlinked = || json!({"cloud": {"state": "unlinked"}});
        assert_eq!(ended("boom", unlinked), failed("SIGN_IN_FAILED", "`portos cloud link` failed: boom"));

        // A real child that fails: `--no-ephemeral` and no daemon.
        let th = TestHome::new();
        let (sign_in, rx) = sign_in(th.path(), SIGN_IN);
        let state = next(&rx);
        assert_eq!(state["cloud"]["error"]["reason"], "SIGN_IN_FAILED", "{state}");
        assert!(state["cloud"]["error"]["message"].as_str().unwrap().contains("daemon"), "{state}");
        until_ended(&sign_in);
    }

    #[test]
    fn another_device_switches_to_device_code() {
        let f = fake(out(0, DEVICE, ""), out(0, DEVICE, ""));
        assert_eq!(
            device_link(&f),
            json!({"cloud": {"state": "linking", "mode": "device", "code": "ABCD-EFGH", "page": "https://port.example/device", "expiresAt": 1_900_000_000}})
        );
        assert_eq!(f.calls.borrow().as_slice(), ["--no-ephemeral --json cloud link --no-wait"]);
        let f = fake(
            out(0, r#"{"linked":true,"state":"linked-offline","connection":"refused"}"#, ""),
            out(7, "", "error: this computer is already linked to Port OS Cloud"),
        );
        assert_eq!(device_link(&f), json!({"cloud": {"state": "linked", "connection": "refused"}}), "already linked is signed in");
        let unreachable = r#"{"linked":false,"state":"unlinked","lastLinkError":{"code":-32000,"message":"Port OS Cloud cannot be reached","data":{"type":"UNAVAILABLE","reason":"CLOUD_UNREACHABLE"}}}"#;
        let f = fake(out(0, unreachable, ""), out(1, "", "error: Port OS Cloud cannot be reached"));
        assert_eq!(device_link(&f), failed("CLOUD_UNREACHABLE", "Port OS Cloud cannot be reached"));

        // Switching stops the browser sign-in's child, and it says nothing more.
        let th = TestHome::new();
        let service = FakeTokenService::start();
        service.configure(&th);
        let (mut sign_in, rx) = sign_in(th.path(), &SIGN_IN[1..]);
        next(&rx);
        sign_in.stop();
        until_ended(&sign_in);
        assert!(rx.try_recv().is_err(), "a stopped sign-in reports nothing");
        assert!(service.requests().iter().all(|r| r.path != "/auth/token"), "nothing was redeemed");
    }

    #[test]
    fn second_sign_in_click_does_not_start_a_second_child() {
        let th = TestHome::new();
        let service = FakeTokenService::start();
        service.configure(&th);
        let mut slot = None;
        let (tx, rx) = mpsc::channel();
        let start = || {
            let (s, r) = sign_in(th.path(), &SIGN_IN[1..]);
            tx.send(r).unwrap();
            Ok(s)
        };
        SignIn::restart(&mut slot, start).unwrap();
        let first_reports = rx.recv().unwrap();
        next(&first_reports);
        let first = slot.as_ref().unwrap().running.clone();
        SignIn::restart(&mut slot, start).unwrap();
        next(&rx.recv().unwrap());
        let deadline = Instant::now() + Duration::from_secs(30);
        while first.load(Ordering::SeqCst) {
            assert!(Instant::now() < deadline, "the first child still runs beside the second");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(first_reports.try_recv().is_err(), "the stopped one reports nothing");
        assert!(slot.as_ref().unwrap().running());
        // Quitting the tray drops it, which ends the child.
        let mut last = slot.take().unwrap();
        last.stop();
        until_ended(&last);
        assert!(SignIn::restart(&mut slot, || Err(io::Error::other("no portos"))).is_err());
        assert!(slot.is_none());
    }
}
