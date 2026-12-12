//! The setup window's **Sign in to Port OS** step: linking this computer
//! to Port OS Cloud with the device-code flow the daemon runs (architecture
//! plan §8, M3/M13). `portos cloud link --no-wait` asks the daemon to start
//! the link and prints its code and sign-in page at once; the daemon waits
//! for approval in the background, and `portos cloud status` shows
//! `linking`, why the last link failed, or the link.
//!
//! The step is required: setup goes on to the agent only once this
//! computer is linked. The CLI and the daemon still work unlinked.
//!
//! **Sign in** opens the sign-in page with the code in it
//! (`verificationUriComplete`), so the user only approves, and the window
//! goes on by itself once the daemon has the link: it feels like a
//! callback without one, which the desktop client cannot have (it allows
//! only the device-code grant, whose tokens alone can pair with the device
//! gateway). The code is shown small, for a sign-in on another device.
//!
//! Linked counts as signed in, whatever the connection to the device
//! gateway is (`refused` until the backend's pairing is deployed).

use serde_json::{Value, json};

use crate::portos::Portos;

/// `portos`'s exit code for a `CONFLICT`: `cloud link` on a computer that is
/// already linked (`ALREADY_LINKED`).
const ALREADY_LINKED: i32 = 7;

/// The page's `cloud` state from a `cloud/status` (or `cloud/link`) answer:
/// `{state}`, where `state` is `linked` (with the `connection`), `linking`
/// (with the `code` to enter, the plain sign-in `page` to show beside it,
/// and when the code expires, `expiresAt`), `failed` (with the `error`,
/// `{reason, message}`) or `unlinked`.
#[must_use]
pub fn page_state(status: &Value) -> Value {
    if status["linked"] == true {
        return json!({"state": "linked", "connection": status["connection"]});
    }
    if status["state"] == "linking" {
        return json!({
            "state": "linking",
            "code": status["userCode"],
            "page": status["verificationUri"],
            "expiresAt": status["expiresAt"],
        });
    }
    if let Some(e) = status.get("lastLinkError").filter(|e| e.is_object()) {
        let reason = e["data"]["reason"].as_str().or_else(|| e["data"]["type"].as_str()).unwrap_or_default();
        return failed(reason, e["message"].as_str().unwrap_or_default());
    }
    json!({"state": "unlinked"})
}

fn failed(reason: &str, message: &str) -> Value {
    json!({"state": "failed", "error": {"reason": reason, "message": message}})
}

/// The sign-in page a `cloud/link` answer names: the address with the code
/// in it (`verificationUriComplete`), so nothing is typed, else the plain
/// one. It is the daemon's, from the token service, never the page's; the
/// tray opens it only if it is `https://` ([`crate::page::is_plain_https`]).
#[must_use]
pub fn sign_in_page(link: &Value) -> Option<String> {
    link["verificationUriComplete"].as_str().or_else(|| link["verificationUri"].as_str()).filter(|u| !u.is_empty()).map(str::to_owned)
}

/// What the page gets for the step (`{cloud: ...}`, see [`page_state`]),
/// and the sign-in page to open.
#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    pub state: Value,
    pub sign_in_page: Option<String>,
}

impl Step {
    fn from(answer: &Value, open: bool) -> Self {
        Self { state: json!({"cloud": page_state(answer)}), sign_in_page: if open { sign_in_page(answer) } else { None } }
    }

    fn failed(reason: &str, message: &str) -> Self {
        Self { state: json!({"cloud": failed(reason, message)}), sign_in_page: None }
    }
}

/// The step as the daemon has it (`portos cloud status`).
#[must_use]
pub fn status(portos: &dyn Portos) -> Step {
    match portos.run(&["--no-ephemeral", "--json", "cloud", "status"]) {
        Ok(o) if o.code == 0 => Step::from(&o.json(), false),
        Ok(o) => Step::failed("SIGN_IN_FAILED", &format!("`portos cloud status` failed: {}", o.message())),
        Err(e) => Step::failed("SIGN_IN_FAILED", &format!("cannot run portos: {e}")),
    }
}

/// **Sign in**: starts the link on the daemon (`portos cloud link
/// --no-wait`), or gets the one already waiting, with its code and the
/// sign-in page to open. A computer already linked is signed in
/// (`ALREADY_LINKED`). A link that could not start has its typed error,
/// from `cloud status`.
#[must_use]
pub fn link(portos: &dyn Portos) -> Step {
    let o = match portos.run(&["--no-ephemeral", "--json", "cloud", "link", "--no-wait"]) {
        Ok(o) => o,
        Err(e) => return Step::failed("SIGN_IN_FAILED", &format!("cannot run portos: {e}")),
    };
    if o.code == 0 {
        return Step::from(&o.json(), true);
    }
    // Already linked is signed in; any other failure is the daemon's last
    // link error.
    let after = status(portos);
    if o.code == ALREADY_LINKED || after.state["cloud"]["state"] == "failed" {
        return after;
    }
    Step::failed("SIGN_IN_FAILED", &format!("`portos cloud link` failed: {}", o.message()))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::io;

    use super::*;
    use crate::portos::Output;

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

    const LINKING: &str = r#"{"linked":false,"state":"linking","userCode":"ABCD-EFGH","verificationUri":"https://port.example/device","verificationUriComplete":"https://port.example/device?user_code=ABCD-EFGH","expiresAt":1900000000}"#;

    #[test]
    fn sign_in_opens_the_page_with_the_code_and_shows_the_code() {
        let f = fake(out(0, LINKING, ""), out(0, LINKING, ""));
        let step = link(&f);
        assert_eq!(step.sign_in_page.as_deref(), Some("https://port.example/device?user_code=ABCD-EFGH"));
        assert_eq!(
            step.state,
            json!({"cloud": {"state": "linking", "code": "ABCD-EFGH", "page": "https://port.example/device", "expiresAt": 1_900_000_000}})
        );
        assert_eq!(f.calls.borrow().as_slice(), ["--no-ephemeral --json cloud link --no-wait"]);
        assert_eq!(status(&f).sign_in_page, None, "only Sign in opens the page");
    }

    #[test]
    fn already_linked_is_signed_in() {
        let f = fake(
            out(0, r#"{"linked":true,"state":"linked-offline","connection":"refused"}"#, ""),
            out(7, "", "error: this computer is already linked to Port OS Cloud"),
        );
        let step = link(&f);
        assert_eq!(step.state, json!({"cloud": {"state": "linked", "connection": "refused"}}), "a refused connection is still signed in");
        assert_eq!(step.sign_in_page, None);
    }

    #[test]
    fn a_link_that_failed_has_the_daemons_typed_error() {
        let error = r#"{"linked":false,"state":"unlinked","lastLinkError":{"code":-32000,"message":"Port OS Cloud cannot be reached","data":{"type":"UNAVAILABLE","reason":"CLOUD_UNREACHABLE"}}}"#;
        let f = fake(out(0, error, ""), out(1, "", "error: Port OS Cloud cannot be reached"));
        assert_eq!(
            link(&f).state,
            json!({"cloud": {"state": "failed", "error": {"reason": "CLOUD_UNREACHABLE", "message": "Port OS Cloud cannot be reached"}}})
        );
        let f = fake(out(0, r#"{"linked":false,"state":"unlinked"}"#, ""), out(1, "", "error: boom"));
        assert_eq!(link(&f).state["cloud"]["error"], json!({"reason": "SIGN_IN_FAILED", "message": "`portos cloud link` failed: boom"}));
        let f = fake(out(4, "", "error: no Port OS daemon is running"), out(4, "", ""));
        assert_eq!(status(&f).state["cloud"]["error"]["reason"], "SIGN_IN_FAILED");
    }

    #[test]
    fn page_state_reads_each_state() {
        assert_eq!(page_state(&json!({"linked": false, "state": "unlinked"})), json!({"state": "unlinked"}));
        let denied =
            json!({"linked": false, "lastLinkError": {"message": "declined", "data": {"type": "DENIED", "reason": "LINK_DENIED"}}});
        assert_eq!(page_state(&denied)["error"]["reason"], "LINK_DENIED");
        assert_eq!(
            sign_in_page(&json!({"verificationUri": "https://port.example/device"})).as_deref(),
            Some("https://port.example/device")
        );
        assert_eq!(sign_in_page(&json!({"verificationUri": ""})), None);
    }
}
