//! The droid's side of a wifedive call ([`crate::wifedive`]): Talk and the
//! wake word start it, End call and Stop end it, and while one is up the
//! page shows it over the droid's own state: awake, in the call's session,
//! with where the call is ([`crate::avatar::Frame::call`]). When the call is
//! over the session ends, so the page says **Call ended** and the droid goes
//! back to sleep, as after a call of its own; a call the person did not end
//! shows its error card first ([`crate::wifedive::cards`]).

use tokio::sync::{mpsc, oneshot};

use super::{Actor, Paths, lock_window};
use crate::avatar::ShortcutPress;
use crate::machine::State;
use crate::settings::{Settings, Voice};
use crate::wifedive::cards::end_card;
use crate::wifedive::{CallLink, Event, is_call_failure, windows_of};

/// Call events queued for the droid before the link waits.
const EVENT_QUEUE: usize = 32;

/// With `voice = "wifedive"`, the call link through the droid's `portos`,
/// watching the route at once; and what it tells the droid.
pub(super) fn link(settings: &Settings, paths: &Paths) -> (Option<CallLink>, mpsc::Receiver<Event>) {
    let (tx, rx) = mpsc::channel(EVENT_QUEUE);
    let link = (settings.voice == Voice::Wifedive).then(|| CallLink::start(paths.portos.clone(), paths.portos_home.clone(), tx));
    (link, rx)
}

impl Actor {
    /// Talk, a click on the character, or the wake word: `start-call` with
    /// the droid's own windows. A click (`click`) learns at once whether it
    /// went; without one, a failure shows on the error card.
    pub(super) fn call_start(&mut self, click: Option<oneshot::Sender<Result<(), String>>>, press: Option<ShortcutPress>) {
        let Some(link) = &self.link else {
            if let Some(click) = click {
                let _ = click.send(Err("the droid has no wifedive call".into()));
            }
            return;
        };
        let (own, processes) = self.own_targets();
        link.start_call(&own, &processes, self.call.seen(), click, press);
    }

    pub(super) fn hotkey_report(&self, mut report: serde_json::Map<String, serde_json::Value>) {
        let worker_and_binding = report.get("worker").and_then(serde_json::Value::as_u64).zip(report.get("binding"));
        if let Some((worker, binding)) = self.call.hotkey
            && worker_and_binding == Some((u64::from(worker), &serde_json::json!(binding)))
            && let Some(link) = &self.link
            && let Some(avatar) = lock_window(&self.window).pid()
        {
            report.insert("avatar".to_owned(), serde_json::json!(avatar));
            link.hotkey_report(report, self.call.seen());
        }
    }

    /// The droid's own windows and its window's process: what a call must never click or type
    /// into, sent with `start-call` and `say`.
    pub(super) fn own_targets(&self) -> (Vec<isize>, Vec<u32>) {
        // The pid under the lock; the window list without it.
        let pid = lock_window(&self.window).pid();
        (pid.map_or_default(windows_of), pid.into_iter().collect())
    }

    /// Whether `id` is the session of the wifedive call that is up.
    pub(super) fn call_session(&self, id: &str) -> bool {
        self.call.up().is_some_and(|(session, _)| session == id)
    }

    /// End call, Stop in the input line, or another agent's `end-session`
    /// with the call's session: `end-call`.
    pub(super) fn call_end(&self) {
        if let Some(link) = &self.link {
            link.end_call(self.call.seen());
        }
    }

    /// What the call link says: where the call is, that it may have changed
    /// unseen (the status is read then), or a failure for the error card.
    pub(super) fn link_event(&mut self, event: Event) {
        match event {
            Event::Status { attributes, since } => {
                let was_up = self.call.up().is_some();
                let changed = self.call.take(attributes, since);
                // However the call ended (the server, the worker gone), the line's own "microphone on"
                // ends with it: the line shows the microphone, not a stuck Stop.
                let over = was_up && self.call.up().is_none() && std::mem::take(&mut self.line.mic);
                if changed || over {
                    self.apply(Vec::new(), None);
                }
                let shakes = self.call.take_refusal_shakes();
                if shakes > 0 {
                    let _ = self.avatar.gestures().show_refusal_shakes(shakes);
                }
                // A call the person did not end says why on the error card (Wifedive CX §5.3).
                if let Some(e) = self.call.take_end().and_then(|(label, working)| end_card(&label, working)) {
                    self.fail(super::code(&e), e.message);
                }
            }
            Event::Reread => {
                if let Some(link) = &self.link {
                    link.read_status(self.call.seen());
                }
            }
            Event::SaySettled => {
                let settled = self.call.settle_start();
                let over = self.call.up().is_none() && std::mem::take(&mut self.line.mic);
                if settled || over {
                    self.apply(Vec::new(), None);
                }
            }
            Event::Failed(e) => {
                // A failed submit is not a starting call: the card replaces it.
                self.call.settle_start();
                // An error with no call state change: no call is up after it, so no Stop either.
                self.line.mic &= self.call.up().is_some();
                self.fail(super::code(&e), e.message);
            }
        }
    }

    /// The call that is up, over the droid's own state in the frame: its
    /// session, and the character awake (thinking while waiting or working). A
    /// failure of the link still shows its card meanwhile.
    pub(super) fn show_call(&mut self) {
        let up = self.call.up();
        self.frame.call = up.map(|(_, phase)| phase.as_str());
        self.frame.call_notice = self.call.notice();
        self.frame.perf = self.call.perf();
        let Some((session, phase)) = up else { return };
        self.frame.session = Some(session.to_owned());
        let failed = matches!(self.machine.state(), State::Error(_)) && self.failure.as_deref().is_some_and(is_call_failure);
        if !failed {
            phase.pose().clone_into(&mut self.frame.state);
            self.frame.reason = None;
        }
    }
}
