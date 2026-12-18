//! `voice = "wifedive"`: the droid's window is the face of a wifedive call,
//! a session with the Skydive worker (`portos-skydive`), which sees the
//! screen and acts on it (`docs/wifedive-cx.md`). The page makes no call of
//! its own and Codex is not in it; the window shows in screen capture like
//! any window and gives the keyboard back to the user's app (`portos-avatar
//! --wifedive`, [`crate::focus_back`]).
//!
//! The droid reaches the call through the local API, with the `portos` it is
//! given (`portos_path`), as `portos devices control wifedive wifedive
//! <MESSAGE>` does ([`CallLink`]): Talk and the wake word send `start-call`
//! with the droid's own windows, Enter in the input line `say`, End call and
//! Stop `end-call`. Where the call is follows the route's attributes, which
//! `portos events --type attributes` prints ([`view`]); the page shows it.
//! Both commands are the worker's children, in a job that ends them when the
//! worker ends however it ends ([`run`]).

use std::path::PathBuf;
#[cfg(test)]
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use portos_jsonrpc::{RpcError, error_codes};
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;

use crate::avatar::ShortcutPress;
use crate::settings::typed;

pub mod cards;
pub mod perf;
mod run;
mod tasks;
pub mod view;
mod watch;

pub use run::{ERROR_FORMAT_ENV, Portos, Said, said};
pub(crate) use tasks::TasksReply;

/// `data.reason` of another agent's `start-session` with wifedive: its
/// session is the Skydive worker's, which the droid does not start for it.
pub const NOT_AVAILABLE: &str = "WIFEDIVE_NOT_AVAILABLE";

/// What `start-session` says.
pub const NOT_AVAILABLE_MESSAGE: &str =
    "another agent can't start a wifedive call through the droid; use `portos wifedive start` or `portos wifedive say`";

/// `data.reason` of a call message the wifedive route refused (`CONFLICT`,
/// exit 7): a call is already running, or no wifedive instance runs.
pub const REFUSED: &str = "WIFEDIVE_REFUSED";
/// `data.reason` of a call message that never reached the route
/// (`UNAVAILABLE`): no `portos`, or no daemon.
pub const UNREACHABLE: &str = "WIFEDIVE_UNREACHABLE";
/// `data.reason` of a call message the route answered with a failure
/// (`UNAVAILABLE`), such as the computer being locked.
pub const CALL_FAILED: &str = "WIFEDIVE_CALL_FAILED";
/// `data.reason` of a call message whose end is unknown (`OUTCOME_UNKNOWN`):
/// it may have reached the route. Read the call's status before retrying.
pub const OUTCOME_UNKNOWN: &str = "WIFEDIVE_OUTCOME_UNKNOWN";

/// Whether `reason` is one of the call link's failures: shown on the error
/// card for a while, then the droid is asleep again.
#[must_use]
pub fn is_link_failure(reason: &str) -> bool {
    [REFUSED, UNREACHABLE, CALL_FAILED, OUTCOME_UNKNOWN].contains(&reason)
}

/// With `voice = "wifedive"`: whether `reason` is a link failure or one of
/// the call's own cards ([`cards`]), shown the same way. The two cards it
/// reuses from the droid's own errors (`AGENT_NOT_READY`, `CALL_FAILED`)
/// count only there: with another voice they stay until what caused them
/// changes.
#[must_use]
pub fn is_call_failure(reason: &str) -> bool {
    is_link_failure(reason) || cards::ALL.contains(&reason)
}

/// The typed refusal of `start-session`: `UNAVAILABLE`, reason [`NOT_AVAILABLE`].
#[must_use]
pub fn not_available() -> RpcError {
    typed(error_codes::UNAVAILABLE, NOT_AVAILABLE, NOT_AVAILABLE_MESSAGE)
}

/// `start-call`'s body: the droid's own windows, by their handle's value,
/// and its avatar's process, which the Skydive worker never clicks or types
/// into (`DisplayGrant::own_windows`, `own_processes`: a process covers its
/// popups and menus too). `trigger` is what asked for it, for the worker's usage statistics
/// (`click`: a click on the character or Talk, which the droid does not tell apart; `wake_word`).
#[must_use]
pub fn start_call_body(own_windows: &[isize], own_processes: &[u32], trigger: &str) -> Value {
    json!({ "own_windows": own_windows, "own_processes": own_processes, "trigger": trigger })
}

/// `say`'s body: the text, and the droid's own windows and process as in `start-call`, for the
/// call it starts when none runs (the droid is in front while its input line is used).
#[must_use]
/// A call it starts was asked for in the droid's window (`trigger` `click`).
pub fn say_body(text: &str, own_windows: &[isize], own_processes: &[u32]) -> Value {
    json!({ "text": text, "own_windows": own_windows, "own_processes": own_processes, "trigger": "click" })
}

/// How long `start-call`, `end-call` and `get-status` may take, the command
/// included.
const SHORT: Duration = Duration::from_secs(10);
/// How long `say` may take: with no call up it starts one and waits for it
/// to open (about 11.5 s at most).
const SAY: Duration = Duration::from_secs(18);

/// What the call link tells the droid.
#[derive(Debug)]
pub enum Event {
    /// The route's status (`callState`, `reason`, `paused`, `busy`, `thinking`): from
    /// `portos events` (`since` none), or a message's answer, asked after
    /// `since` attribute updates. Such an answer is older than any update
    /// that came after it was asked, so the droid keeps it only when none did.
    Status { attributes: Map<String, Value>, since: Option<u64> },
    /// The status may have changed unseen: the attribute watch (re)started,
    /// it missed events (`gap`), or the wifedive instance changed (stopped,
    /// restarted). The droid reads the status.
    Reread,
    /// The `say` that started this droid's call (or went into it) is over, however it went: the
    /// call the droid showed connecting at once is now what the route says.
    SaySettled,
    /// A message nobody waits on failed: the error card says why.
    Failed(RpcError),
}

/// What happens with a message's failure.
enum Then {
    /// A click on Talk: the page shows the card (a 409 with the message).
    Click(oneshot::Sender<Result<(), String>>),
    /// Enter in the input line: the page keeps the text, and the error card
    /// says why.
    Said(oneshot::Sender<bool>),
    /// Nobody waits: the error card says why.
    Card,
    /// Only logged (reading the status).
    Quiet,
}

/// A message for the route, waiting its turn.
struct Outgoing {
    message: &'static str,
    body: Value,
    within: Duration,
    seen: u64,
    then: Then,
}

/// The droid's link to the wifedive route. Dropping it ends the attribute
/// watch and the message being sent, and their `portos` commands.
pub struct CallLink {
    /// The messages, sent one at a time in the order asked: Talk then End
    /// call never reach the route the other way round.
    outgoing: mpsc::UnboundedSender<Outgoing>,
    portos: Portos,
    _tasks: JoinSet<()>,
    /// The messages the link was asked to send, by name, in order: what the
    /// worker's tests check.
    #[cfg(test)]
    pub(crate) asked: std::sync::Arc<Mutex<Vec<&'static str>>>,
}

impl CallLink {
    /// The link through `portos` (`portos_path`) for the Port OS home `home`.
    /// It starts watching the route's attributes at once. Needs a Tokio
    /// runtime.
    #[must_use]
    pub fn start(portos: PathBuf, home: PathBuf, events: mpsc::Sender<Event>) -> CallLink {
        let portos = Portos::new(portos, home);
        let (outgoing, queue) = mpsc::unbounded_channel();
        let mut tasks = JoinSet::new();
        tasks.spawn(watch::attributes(portos.clone(), events.clone()));
        tasks.spawn(send_in_turn(portos.clone(), queue, events));
        CallLink {
            outgoing,
            portos,
            _tasks: tasks,
            #[cfg(test)]
            asked: std::sync::Arc::default(),
        }
    }

    /// Talk, or the wake word: `start-call` with the droid's own windows.
    /// `click` gets whether it was sent, or why not; without one (the wake
    /// word) a failure shows on the error card. `seen`: the attribute
    /// updates the droid has had.
    pub fn start_call(
        &self,
        own_windows: &[isize],
        own_processes: &[u32],
        seen: u64,
        click: Option<oneshot::Sender<Result<(), String>>>,
        press: Option<ShortcutPress>,
    ) {
        let trigger = if click.is_some() { "click" } else { "wake_word" };
        let then = click.map_or(Then::Card, Then::Click);
        let mut body = start_call_body(own_windows, own_processes, trigger);
        if let Some(press) = press {
            body["shortcut_press"] = json!(press);
        }
        self.send("start-call", body, SHORT, seen, then);
    }

    /// Enter in the input line: `say` with the typed text, into the call
    /// (the route starts one if none runs). `said` gets whether it went in.
    pub fn say(&self, text: &str, own: (&[isize], &[u32]), seen: u64, said: oneshot::Sender<bool>) {
        self.send("say", say_body(text, own.0, own.1), SAY, seen, Then::Said(said));
    }

    /// End call, or Stop in the input line: `end-call`. A failure shows on
    /// the error card.
    pub fn end_call(&self, seen: u64) {
        self.send("end-call", json!({}), SHORT, seen, Then::Card);
    }

    /// Reads the call's status (`get-status`).
    pub fn read_status(&self, seen: u64) {
        self.send("get-status", json!({}), SHORT, seen, Then::Quiet);
    }

    pub(crate) fn hotkey_report(&self, report: Map<String, Value>, seen: u64) {
        self.send("get-status", json!({"hotkey_report": report}), SHORT, seen, Then::Quiet);
    }

    fn send(&self, message: &'static str, body: Value, within: Duration, seen: u64, then: Then) {
        #[cfg(test)]
        self.asked.lock().unwrap_or_else(PoisonError::into_inner).push(message);
        // The queue ends only with the link.
        let _ = self.outgoing.send(Outgoing { message, body, within, seen, then });
    }
}

/// What a click's 409 says when its call message failed: `[REASON] message`, so the page picks
/// its card by the typed reason (`avatar.js`), and the words go under Details.
fn click_refusal(e: &RpcError) -> String {
    match e.data.as_ref().and_then(|d| d["reason"].as_str()) {
        Some(reason) => format!("[{reason}] {}", e.message),
        None => e.message.clone(),
    }
}

/// Sends the messages of `queue`, one at a time, until the link goes.
async fn send_in_turn(portos: Portos, mut queue: mpsc::UnboundedReceiver<Outgoing>, events: mpsc::Sender<Event>) {
    while let Some(Outgoing { message, body, within, seen, then }) = queue.recv().await {
        let answer = portos.dispatch(message, &body, within).await;
        settle(message, answer, seen, then, &events).await;
    }
}

// The host appends instance=agent to stderr. Mark this subset for Delete my data.
// Never copy the CLI's error text into logs. It can contain untrusted data.
fn call_diagnostic(message: &str, error: &RpcError) -> String {
    let quiet = error.data.as_ref().and_then(|d| d["reason"].as_str()).is_some_and(cards::is_quiet);
    let detail = if quiet { "ended quietly: the computer went to sleep" } else { "failed" };
    format!("agent: [wifedive] {message} {detail}")
}

/// Tells the droid and whoever waits how `message` went.
async fn settle(message: &str, answer: Result<Value, RpcError>, seen: u64, then: Then, events: &mpsc::Sender<Event>) {
    let said = matches!(then, Then::Said(_));
    settle_message(message, answer, seen, then, events).await;
    if said {
        let _ = events.send(Event::SaySettled).await;
    }
}

async fn settle_message(message: &str, answer: Result<Value, RpcError>, seen: u64, then: Then, events: &mpsc::Sender<Event>) {
    match answer {
        Ok(answer) => {
            if let Some(attributes) = answer["response"]["body"].as_object().filter(|b| b.contains_key("callState")) {
                let _ = events.send(Event::Status { attributes: attributes.clone(), since: Some(seen) }).await;
            }
            match then {
                Then::Click(reply) => drop(reply.send(Ok(()))),
                Then::Said(reply) => drop(reply.send(true)),
                Then::Card | Then::Quiet => {}
            }
        }
        Err(e) if e.data.as_ref().and_then(|d| d["reason"].as_str()).is_some_and(cards::is_quiet) => {
            // The computer went to sleep, which ended the call: the person did it, so no card. The
            // droid sleeps, as when the route's own status says so. Its words (from `portos`'s
            // stderr) are not logged.
            eprintln!("{}", call_diagnostic(message, &e));
            match then {
                Then::Click(reply) => drop(reply.send(Err(click_refusal(&e)))),
                Then::Said(reply) => drop(reply.send(false)),
                Then::Card | Then::Quiet => {}
            }
            let idle = json!({"callState": "idle", "reason": cards::SUSPENDED}).as_object().cloned().unwrap_or_default();
            let _ = events.send(Event::Status { attributes: idle, since: Some(seen) }).await;
        }
        Err(e) => {
            eprintln!("{}", call_diagnostic(message, &e));
            match then {
                Then::Click(reply) => drop(reply.send(Err(click_refusal(&e)))),
                Then::Said(reply) => {
                    let _ = reply.send(false);
                    let _ = events.send(Event::Failed(e)).await;
                }
                Then::Card => drop(events.send(Event::Failed(e)).await),
                // No wifedive instance runs, or no daemon: no call is up.
                Then::Quiet if no_route(&e) => {
                    let idle = json!({"callState": "idle", "settings": {"hotkey": false}}).as_object().cloned().unwrap_or_default();
                    let _ = events.send(Event::Status { attributes: idle, since: Some(seen) }).await;
                }
                Then::Quiet => {}
            }
        }
    }
}

/// Whether `e` says there is no wifedive route to reach: no single running
/// wifedive instance ([`REFUSED`]: `portos` exits 7 for nothing else on
/// `get-status`), or no daemon ([`UNREACHABLE`]).
fn no_route(e: &RpcError) -> bool {
    let reason = e.data.as_ref().and_then(|d| d.get("reason")).and_then(Value::as_str);
    matches!(reason, Some(REFUSED | UNREACHABLE))
}

/// The visible top-level windows of process `pid` (the droid's window), by
/// their handle's value, from the window list alone (no process is opened).
/// Empty where there are none, or off Windows.
#[must_use]
pub fn windows_of(pid: u32) -> Vec<isize> {
    #[cfg(windows)]
    {
        portos_windows_desktop::windows_of_process(pid).into_iter().map(|w| w.0).collect()
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]
    use super::*;

    #[test]
    fn call_diagnostics_tag_only_fixed_labels() {
        let e = RpcError::new(error_codes::UNAVAILABLE, portos_testkit::skydive::FAKE_SECRETS.join(" "));
        let failed = call_diagnostic("start-call", &e);
        let suspended = call_diagnostic("say", &e.with_data("reason", json!(cards::SUSPENDED)));
        // Keep the diagnostic out of assertion output even if it contains the fake secrets.
        let failure_is_safe = failed == "agent: [wifedive] start-call failed";
        let suspend_is_safe = suspended == "agent: [wifedive] say ended quietly: the computer went to sleep";
        assert!(failure_is_safe && suspend_is_safe);
    }

    #[test]
    fn start_session_is_refused_typed() {
        let e = not_available();
        assert_eq!(e.code, error_codes::UNAVAILABLE);
        let data = e.data.unwrap();
        assert_eq!((&data["type"], &data["reason"]), (&json!("UNAVAILABLE"), &json!(NOT_AVAILABLE)));
        assert!(e.message.contains("portos wifedive"), "{}", e.message);
    }

    #[test]
    fn start_call_names_the_droids_windows_as_numbers() {
        assert_eq!(
            start_call_body(&[66_310, 1], &[4242], "click"),
            json!({"own_windows": [66_310, 1], "own_processes": [4242], "trigger": "click"})
        );
        assert_eq!(start_call_body(&[], &[], "wake_word"), json!({"own_windows": [], "own_processes": [], "trigger": "wake_word"}));
        assert_eq!(say_body("hi", &[7], &[42]), json!({"text": "hi", "own_windows": [7], "own_processes": [42], "trigger": "click"}));
    }

    #[test]
    fn a_process_with_no_window_has_none() {
        // Process 0 (the idle process) owns no top-level window.
        assert_eq!(windows_of(0), Vec::<isize>::new());
    }

    #[test]
    fn the_links_failures_are_its_four_reasons() {
        for reason in [REFUSED, UNREACHABLE, CALL_FAILED, OUTCOME_UNKNOWN] {
            assert!(is_link_failure(reason), "{reason}");
        }
        assert!(!is_link_failure(NOT_AVAILABLE));
        for reason in cards::ALL {
            assert!(is_call_failure(reason) && !is_link_failure(reason), "{reason}: the call's own card");
        }
        assert!(is_call_failure(OUTCOME_UNKNOWN) && !is_call_failure("CODEX_EXITED"));
        assert!(!is_link_failure("CODEX_EXITED"));
    }

    /// A message's answer becomes a status for the droid, stamped with the
    /// updates seen when it was asked; a click is answered either way, and
    /// only a failure nobody waits on reaches the card.
    #[tokio::test]
    async fn answers_and_failures_reach_the_droid_and_the_page() {
        let (tx, mut rx) = mpsc::channel(4);
        let answer = json!({"outcome": "completed", "response": {"body": {"callState": "connecting", "busy": false}}});
        let (click, clicked) = oneshot::channel();
        settle("start-call", Ok(answer), 3, Then::Click(click), &tx).await;
        assert_eq!(clicked.await.unwrap(), Ok(()));
        let Some(Event::Status { attributes, since }) = rx.recv().await else { panic!("no status") };
        assert_eq!((attributes["callState"].as_str(), since), (Some("connecting"), Some(3)));

        let failure = || typed(error_codes::CONFLICT, REFUSED, "a call is already running");
        let (click, clicked) = oneshot::channel();
        settle("start-call", Err(failure()), 3, Then::Click(click), &tx).await;
        assert_eq!(clicked.await.unwrap(), Err("[WIFEDIVE_REFUSED] a call is already running".to_owned()), "its card by its reason");
        assert!(rx.try_recv().is_err(), "the click's page shows it: no card from the worker");

        let (said, sent) = oneshot::channel();
        settle("say", Err(failure()), 3, Then::Said(said), &tx).await;
        assert!(!sent.await.unwrap());
        assert!(matches!(rx.recv().await, Some(Event::Failed(e)) if e.message == "a call is already running"));
        assert!(matches!(rx.recv().await, Some(Event::SaySettled)));
        let other = typed(error_codes::UNAVAILABLE, CALL_FAILED, "the computer is locked");
        settle("get-status", Err(other), 3, Then::Quiet, &tx).await;
        assert!(rx.try_recv().is_err(), "reading the status fails quietly");
        // No wifedive instance: no call is up.
        settle("get-status", Err(failure()), 3, Then::Quiet, &tx).await;
        let Some(Event::Status { attributes, since }) = rx.recv().await else { panic!("no status") };
        assert_eq!((attributes["callState"].as_str(), since), (Some("idle"), Some(3)));
    }

    /// A `say` that waited for a call the computer's sleep ended: not said, no card (no
    /// `Event::Failed`), and the droid goes to sleep on an idle status with the quiet reason.
    #[tokio::test]
    async fn a_say_ended_by_sleep_puts_the_droid_to_sleep_without_a_card() {
        let (tx, mut rx) = mpsc::channel(4);
        let (said, sent) = oneshot::channel();
        let slept = typed(error_codes::UNAVAILABLE, cards::SUSPENDED, "the call ended: the computer went to sleep");
        settle("say", Err(slept), 5, Then::Said(said), &tx).await;
        assert!(!sent.await.unwrap(), "nothing was said");
        let Some(Event::Status { attributes, since }) = rx.recv().await else { panic!("no status") };
        assert!(matches!(rx.recv().await, Some(Event::SaySettled)));
        assert_eq!(
            (attributes["callState"].as_str(), attributes["reason"].as_str(), since),
            (Some("idle"), Some(cards::SUSPENDED), Some(5))
        );
        assert!(rx.try_recv().is_err(), "no card");
    }
}
