//! Where a wifedive call is, as the droid's page shows it, from the route's
//! attributes (`callState`, `paused`, `busy`, `thinking`, `microphone`, `micLevel`, `refused`, `notice`).
//!
//! | `callState` | flags | page |
//! |---|---|---|
//! | `connecting` | | Connecting… |
//! | `open` | `paused` | Paused |
//! | `open` | `busy` | Working |
//! | `open` | `thinking` | Thinking |
//! | `open` | | Listening |
//! | `closing` | | Call ended |
//! | `idle` | | no call: the droid sleeps |

use serde_json::{Map, Value};

use super::cards::CallNotice;

/// Where a call that is up is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Connecting,
    Listening,
    /// The server accepted the user's turn and has yet to respond.
    Thinking,
    /// Commands are running on the desktop (`busy`).
    Working,
    /// The user took the mouse; the model waits (`paused`).
    Paused,
    /// The call is closing.
    Ended,
}

impl Phase {
    /// The phase the attributes say, or `None` when no call is up (`idle`,
    /// or a `callState` this droid does not know).
    #[must_use]
    pub fn of(attributes: &Map<String, Value>) -> Option<Phase> {
        let flag = |name: &str| attributes.get(name).and_then(Value::as_bool).unwrap_or(false);
        match attributes.get("callState").and_then(Value::as_str)? {
            "connecting" => Some(Phase::Connecting),
            "open" if flag("paused") => Some(Phase::Paused),
            "open" if flag("busy") => Some(Phase::Working),
            "open" if flag("thinking") => Some(Phase::Thinking),
            "open" => Some(Phase::Listening),
            "closing" => Some(Phase::Ended),
            _ => None,
        }
    }

    /// Its name in the page's frame ([`crate::avatar::Frame::call`]).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Phase::Connecting => "connecting",
            Phase::Listening => "listening",
            Phase::Thinking => "thinking",
            Phase::Working => "working",
            Phase::Paused => "paused",
            Phase::Ended => "ended",
        }
    }

    /// The droid uses its thinking pose both while waiting and while working.
    #[must_use]
    pub fn pose(self) -> &'static str {
        match self {
            Phase::Thinking | Phase::Working => "thinking",
            _ => "listening",
        }
    }
}

/// The call as the droid follows it: the route's latest attributes, how many
/// updates came, and the call that is up, with the session the page knows
/// it by.
#[derive(Debug, Default)]
pub struct CallView {
    /// The worker whose setting the avatar follows, even while the call is idle.
    pub hotkey: Option<(u32, [u8; 2])>,
    attributes: Map<String, Value>,
    seen: u64,
    calls: u64,
    up: Option<(String, Phase)>,
    notice: Option<CallNotice>,
    refused: u64,
    refusal_shakes: u64,
    /// The route's `reason` when the call that was up ended, and whether it was working then,
    /// until [`Self::take_end`].
    ended: Option<(String, bool)>,
    /// A call was asked for (text submitted) and the route has not said so yet: `up` shows
    /// it connecting at once, until the route's own state or the end of the `say`.
    starting: bool,
}

impl CallView {
    /// Attribute updates had so far: a message's answer asked after these
    /// is kept only if no other came since ([`super::Event::Status`]).
    #[must_use]
    pub fn seen(&self) -> u64 {
        self.seen
    }

    /// The call that is up: its session and phase.
    #[must_use]
    pub fn up(&self) -> Option<(&str, Phase)> {
        self.up.as_ref().map(|(s, p)| (s.as_str(), *p))
    }

    /// The nonfatal card for the current call, if any.
    #[must_use]
    pub fn notice(&self) -> Option<CallNotice> {
        self.notice
    }

    /// Takes the route's `attributes`: an update (`since` none), or a
    /// message's answer asked after `since` updates, dropped when an update
    /// came since. True when the view changed.
    pub fn take(&mut self, attributes: Map<String, Value>, since: Option<u64>) -> bool {
        // Status reads are serialized. An intervening call event can supersede the
        // phase but never the setting, which only a full read carries.
        let before_hotkey = self.hotkey;
        if attributes.contains_key("settings") {
            let worker = attributes.get("hotkeyWorker").and_then(Value::as_u64).and_then(|id| u32::try_from(id).ok());
            let chord = attributes.get("hotkeyChord").cloned().and_then(|v| serde_json::from_value(v).ok());
            self.hotkey = worker.zip(chord);
        }
        let changed = before_hotkey != self.hotkey;
        match since {
            None => self.seen += 1,
            Some(n) if n != self.seen => return changed,
            Some(_) => {}
        }
        let before_level = self.mic_level();
        let before_perf = self.perf();
        self.attributes.extend(attributes);
        let before = self.up.clone();
        let real = Phase::of(&self.attributes);
        // An idle update from before the route began the call must not undo "starting"; an answer does.
        let phase = if self.starting && real.is_none() && since.is_none() {
            Some(Phase::Connecting)
        } else {
            if real.is_some() || since.is_some() {
                self.starting = false;
            }
            real
        };
        self.up = match (phase, self.up.take()) {
            (None, _) => None,
            (Some(phase), Some((session, _))) => Some((session, phase)),
            (Some(phase), None) => {
                self.calls += 1;
                Some((format!("wifedive-{}", self.calls), phase))
            }
        };
        if let (Some((_, was)), None) = (&before, &self.up) {
            let working = *was == Phase::Working;
            self.ended = self.attributes.get("reason").and_then(Value::as_str).map(|r| (r.to_owned(), working));
        }
        let previous_notice = self.notice;
        self.update_signals(before.as_ref().map(|(_, phase)| *phase));
        changed
            || self.up != before
            || self.notice != previous_notice
            || self.mic_level().to_bits() != before_level.to_bits()
            || self.perf() != before_perf
    }

    /// Text was submitted: with no call up, the call is connecting now, before the route says so.
    /// True when the view changed.
    pub fn begin_start(&mut self) -> bool {
        if self.up.is_some() {
            return false;
        }
        self.starting = true;
        // Answers asked before the submit are older than it.
        self.seen += 1;
        self.calls += 1;
        self.up = Some((format!("wifedive-{}", self.calls), Phase::Connecting));
        true
    }

    /// The submit settled (said, or failed): what the route's attributes say is the truth again.
    /// True when the view changed.
    pub fn settle_start(&mut self) -> bool {
        if !std::mem::take(&mut self.starting) {
            return false;
        }
        let before = self.up.clone();
        self.up = match (Phase::of(&self.attributes), self.up.take()) {
            (Some(phase), Some((session, _))) => Some((session, phase)),
            _ => None,
        };
        self.notice = None;
        self.up != before
    }

    /// How loud the user is, 0 to 1 (`micLevel`): 0 with no call open or none reported.
    #[must_use]
    pub fn mic_level(&self) -> f32 {
        #[allow(clippy::cast_possible_truncation)] // 0..1 after the clamp
        self.attributes.get("micLevel").and_then(Value::as_f64).map_or(0.0, |v| v.clamp(0.0, 1.0) as f32)
    }

    /// The performance panel ([`super::perf`]): while a call is open (not connecting, not ended)
    /// and the instance's `performance_stats` setting is on.
    #[must_use]
    pub fn perf(&self) -> Option<super::perf::Panel> {
        let open = self.up().is_some_and(|(_, phase)| !matches!(phase, Phase::Connecting | Phase::Ended));
        (open && super::perf::enabled(self.attributes.get("settings"))).then(|| super::perf::Panel::of(self.attributes.get("perf")))
    }

    fn update_signals(&mut self, previous: Option<Phase>) {
        let phase = self.up().map(|(_, phase)| phase);
        let active = !matches!(phase, None | Some(Phase::Ended));
        let open = active && phase != Some(Phase::Connecting);
        // Count the final sample even if the watcher skipped straight to idle. Never
        // replay a previous call's retained count on initial idle status or a reread.
        if previous.is_none() || phase == Some(Phase::Connecting) || (open && previous == Some(Phase::Ended)) {
            self.refused = 0;
        }
        let just_ended = previous.is_some() && self.attributes.get("callState").is_some_and(|state| state == "idle");
        if let Some(refused) = self.attributes.remove("refused")
            && (open || phase == Some(Phase::Ended) || just_ended)
            && refused["reason"] == "ELEVATED_TARGET"
            && let Some(count) = refused["count"].as_u64()
            && count > self.refused
        {
            self.refusal_shakes = self.refusal_shakes.saturating_add(count - self.refused);
            self.refused = count;
        }
        if !open {
            self.attributes.remove("micLevel");
            self.attributes.remove("microphone");
            // The next call's panel starts from dashes, not the last call's numbers.
            self.attributes.remove("perf");
        }
        if !active {
            self.attributes.remove("notice");
            self.notice = None;
            return;
        }
        self.notice = if open && matches!(self.attributes.get("microphone").and_then(Value::as_str), Some("lost" | "absent")) {
            Some(CallNotice::MicrophoneUnavailable)
        } else {
            self.attributes.get("notice").and_then(Value::as_str).and_then(CallNotice::from_code)
        };
    }

    /// One head shake for each new elevated refusal, including those coalesced into one update.
    pub fn take_refusal_shakes(&mut self) -> u64 {
        std::mem::take(&mut self.refusal_shakes)
    }

    /// The route's `reason` for the call that ended last, once, and whether a desktop action was
    /// running when it ended: the droid's card for it (`cards::end_card`) when the person did not
    /// end it.
    pub fn take_end(&mut self) -> Option<(String, bool)> {
        self.ended.take()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use serde_json::json;

    use super::*;

    fn attrs(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn hotkey_follows_settings_even_when_only_the_worker_changes() {
        let mut v = CallView::default();
        let status =
            |id: u32| attrs(json!({"settings": {"hotkey": true}, "hotkeyWorker": id, "hotkeyChord": [3, 87], "callState": "idle"}));
        assert_eq!(v.hotkey, None);
        assert!(v.take(status(7), Some(0)));
        assert!(!v.take(status(7), Some(0)));
        assert!(v.take(attrs(json!({"callState": "open"})), None));
        assert_eq!(v.hotkey, Some((7, [3, 87])));
        assert!(v.take(status(8), Some(0)));
        assert_eq!(v.hotkey, Some((8, [3, 87])));
        assert_eq!(v.up().map(|(_, phase)| phase), Some(Phase::Listening));
        assert!(v.take(attrs(json!({"settings": {"hotkey": false}})), Some(1)));
        assert_eq!(v.hotkey, None);
    }

    #[test]
    fn the_performance_panel_needs_the_setting_and_an_open_call() {
        let perf = |clicks: u64| json!({"elapsedMs": 2_000, "clicks": clicks, "actions": clicks, "call": {"clicksPerSec": 0.5}});
        let mut v = CallView::default();
        v.take(attrs(json!({"settings": {"performance_stats": false}, "callState": "idle"})), Some(0));
        v.take(attrs(json!({"callState": "open", "perf": perf(1)})), None);
        assert_eq!(v.perf(), None, "the setting is off");
        assert!(v.take(attrs(json!({"settings": {"performance_stats": true}, "callState": "open"})), Some(1)));
        assert_eq!(v.perf().and_then(|p| p.clicks), Some(1));
        // A new second's numbers change the view; the same ones do not.
        assert!(v.take(attrs(json!({"callState": "open", "perf": perf(2)})), None));
        assert!(!v.take(attrs(json!({"callState": "open", "perf": perf(2)})), None));
        assert_eq!(v.perf().and_then(|p| p.clicks_per_sec), Some(0.5));
        // The call ends: no panel, and the next call starts from dashes.
        assert!(v.take(attrs(json!({"callState": "idle"})), None));
        assert_eq!(v.perf(), None);
        v.take(attrs(json!({"callState": "connecting"})), None);
        assert_eq!(v.perf(), None, "not while connecting");
        v.take(attrs(json!({"callState": "open"})), None);
        assert_eq!(v.perf(), Some(crate::wifedive::perf::Panel::default()));
    }

    #[test]
    fn a_submit_shows_the_call_connecting_until_the_route_says_otherwise() {
        let mut v = CallView::default();
        assert!(v.begin_start());
        assert_eq!(v.up(), Some(("wifedive-1", Phase::Connecting)));
        // An idle update from before the call began does not undo it.
        v.take(attrs(json!({"callState": "idle"})), None);
        assert_eq!(v.up(), Some(("wifedive-1", Phase::Connecting)));
        v.take(attrs(json!({"callState": "open"})), None);
        assert_eq!(v.up(), Some(("wifedive-1", Phase::Listening)), "same session, now active");
        assert!(!v.settle_start());
        // A failed submit: back to no call.
        let mut v = CallView::default();
        v.take(attrs(json!({"callState": "idle"})), None);
        assert!(v.begin_start());
        assert!(v.settle_start());
        assert_eq!(v.up(), None);
        // An open call: nothing to show early.
        v.take(attrs(json!({"callState": "open"})), None);
        assert!(!v.begin_start());
    }

    /// The server ends the call while the submit's `say` is still in flight: nothing is up, with the
    /// reason kept for the card, and the submit settling later changes nothing.
    #[test]
    fn a_call_the_server_ends_during_a_say_is_over() {
        let mut v = CallView::default();
        assert!(v.begin_start());
        v.take(attrs(json!({"callState": "open"})), None);
        assert!(v.take(attrs(json!({"callState": "idle", "reason": "server"})), None));
        assert_eq!(v.up(), None);
        assert_eq!(v.take_end(), Some(("server".to_owned(), false)));
        assert!(!v.settle_start(), "already settled by the route's own state");
        assert_eq!(v.up(), None);
        // Ended before the route ever said open: the settle of the say ends the optimistic call.
        let mut v = CallView::default();
        assert!(v.begin_start());
        v.take(attrs(json!({"callState": "idle", "reason": "server"})), None);
        assert_eq!(v.up().map(|(_, p)| p), Some(Phase::Connecting));
        assert!(v.settle_start());
        assert_eq!(v.up(), None);
    }

    #[test]
    fn the_reason_a_call_ended_is_kept_once() {
        let mut v = CallView::default();
        assert!(v.take(attrs(json!({"callState": "open", "reason": null})), None));
        assert_eq!(v.take_end(), None, "up: not ended");
        assert!(v.take(attrs(json!({"callState": "idle", "reason": "connection_lost"})), None));
        assert_eq!(v.take_end(), Some(("connection_lost".to_owned(), false)));
        assert_eq!(v.take_end(), None, "once");
        // Ended while an action ran: the card says it may not have finished (CX C1).
        v.take(attrs(json!({"callState": "open", "busy": true, "reason": null})), None);
        v.take(attrs(json!({"callState": "idle", "busy": false, "reason": "connection_lost"})), None);
        assert_eq!(v.take_end(), Some(("connection_lost".to_owned(), true)));
        // No call was up: nothing ended.
        v.take(attrs(json!({"callState": "idle", "reason": "server"})), None);
        assert_eq!(v.take_end(), None);
    }

    #[test]
    fn thinking_has_its_own_label_and_yields_to_working_and_paused() {
        let mut v = CallView::default();
        assert!(v.take(attrs(json!({"callState": "open", "thinking": true})), None));
        let (_, phase) = v.up().unwrap();
        assert_eq!((phase, phase.pose(), phase.as_str()), (Phase::Thinking, "thinking", "thinking"));
        assert!(v.take(attrs(json!({"busy": true})), None));
        assert_eq!(v.up().unwrap().1, Phase::Working);
        assert!(v.take(attrs(json!({"paused": true})), None));
        assert_eq!(v.up().unwrap().1, Phase::Paused);
        assert!(v.take(attrs(json!({"paused": false, "busy": false, "thinking": false})), None));
        assert_eq!(v.up().unwrap().1, Phase::Listening);
    }

    #[test]
    fn call_states_map_to_the_pages() {
        let phase = |v: Value| Phase::of(&attrs(v)).map(Phase::as_str);
        assert_eq!(phase(json!({"callState": "connecting"})), Some("connecting"));
        assert_eq!(phase(json!({"callState": "open", "paused": false, "busy": false})), Some("listening"));
        assert_eq!(phase(json!({"callState": "open", "busy": true})), Some("working"));
        assert_eq!(phase(json!({"callState": "open", "busy": true, "paused": true})), Some("paused"), "paused wins: nothing runs");
        assert_eq!(phase(json!({"callState": "closing"})), Some("ended"));
        assert_eq!(phase(json!({"callState": "idle", "reason": "user_stop"})), None);
        assert_eq!(phase(json!({"callState": "something-new"})), None);
        assert_eq!(phase(json!({"busy": true})), None, "no callState: no call");
        assert_eq!(Phase::Working.pose(), "thinking");
        assert_eq!(Phase::Paused.pose(), "listening");
    }

    #[test]
    fn an_unreadable_notice_changes_the_view_without_ending_the_call() {
        let mut v = CallView::default();
        v.take(attrs(json!({"callState": "open"})), None);
        let notice = attrs(json!({"notice": "SKYDIVE_STORE_UNREADABLE"}));
        assert!(v.take(notice.clone(), None));
        assert_eq!(v.notice(), Some(CallNotice::SavedTasksUnreadable));
        assert_eq!(v.up(), Some(("wifedive-1", Phase::Listening)));
        assert_eq!(v.take_end(), None);
        assert!(!v.take(notice, None));
        v.take(attrs(json!({"callState": "idle"})), None);
        v.take(attrs(json!({"callState": "connecting"})), None);
        assert_eq!(v.notice(), None);
        assert_eq!(v.up(), Some(("wifedive-2", Phase::Connecting)));
    }

    #[test]
    fn a_refused_history_notice_shows_while_the_call_goes_on() {
        let mut v = CallView::default();
        v.take(attrs(json!({"callState": "open"})), None);
        assert!(v.take(attrs(json!({"notice": "SKYDIVE_HISTORY_REFUSED"})), None));
        assert_eq!(v.notice(), Some(CallNotice::HistoryRefused));
        assert_eq!(v.take_end(), None);
        assert_eq!(serde_json::to_value(CallNotice::HistoryRefused).unwrap(), json!("SKYDIVE_HISTORY_REFUSED"));
        // A code this droid does not know has no card.
        assert!(v.take(attrs(json!({"notice": "SKYDIVE_SOMETHING_NEW"})), None));
        assert_eq!(v.notice(), None);
    }

    #[test]
    fn only_new_elevated_refusals_queue_shakes() {
        let mut v = CallView::default();
        v.take(attrs(json!({"callState": "open", "refused": {"reason": "ELEVATED_TARGET", "count": 0}})), None);
        for reason in ["OUTSIDE_GRANT", "OWN_WINDOW"] {
            v.take(attrs(json!({"refused": {"reason": reason, "count": 1}})), None);
            assert_eq!(v.take_refusal_shakes(), 0);
        }
        let refused = |count| attrs(json!({"refused": {"reason": "ELEVATED_TARGET", "count": count}}));
        v.take(refused(1), None);
        assert_eq!(v.take_refusal_shakes(), 1);
        v.take(refused(1), Some(v.seen()));
        assert_eq!(v.take_refusal_shakes(), 0, "a status reread repeats the count");
        v.take(refused(3), None);
        assert_eq!(v.take_refusal_shakes(), 2, "both coalesced bumps");
        v.take(refused(4), Some(v.seen() - 1));
        assert_eq!(v.take_refusal_shakes(), 0, "stale status");
        for state in ["idle", "connecting"] {
            v.take(attrs(json!({"callState": state})), None);
            v.take(attrs(json!({"callState": "open"})), None);
            assert_eq!(v.take_refusal_shakes(), 0, "the last call's count is discarded");
            v.take(refused(1), None);
            assert_eq!(v.take_refusal_shakes(), 1, "a new call starts counting from zero");
        }
    }

    #[test]
    fn the_last_refusal_plays_once_even_if_the_watch_skips_closing() {
        let status = |state, count| attrs(json!({"callState": state, "refused": {"reason": "ELEVATED_TARGET", "count": count}}));
        let mut v = CallView::default();
        v.take(status("idle", 4), Some(0));
        assert_eq!(v.take_refusal_shakes(), 0, "no replay on startup");
        for last in ["closing", "idle"] {
            v.take(status("open", 1), None);
            assert_eq!(v.take_refusal_shakes(), 1);
            v.take(status(last, 2), None);
            assert_eq!(v.take_refusal_shakes(), 1);
            v.take(status(last, 2), Some(v.seen()));
            v.take(status("idle", 2), None);
            assert_eq!(v.take_refusal_shakes(), 0, "no replay at idle");
        }
    }

    #[test]
    fn a_failed_start_after_two_refusals_queues_no_more_shakes() {
        let mut v = CallView::default();
        let status = |state, count| attrs(json!({"callState": state, "refused": {"reason": "ELEVATED_TARGET", "count": count}}));
        v.take(status("open", 0), None);
        v.take(status("idle", 2), None);
        assert_eq!(v.take_refusal_shakes(), 2);

        v.take(status("connecting", 0), None);
        v.take(status("idle", 0), None);
        assert_eq!(v.take_refusal_shakes(), 0);

        v.take(status("open", 1), None);
        assert_eq!(v.take_refusal_shakes(), 1, "the next call counts from zero");
    }

    #[test]
    fn microphone_notice_clears_on_recovery_in_the_same_call() {
        let mut v = CallView::default();
        v.take(attrs(json!({"callState": "connecting", "microphone": "absent"})), None);
        assert_eq!(v.notice(), None);
        v.take(attrs(json!({"callState": "open", "microphone": "live"})), None);
        let open = v.up().map(|(_, phase)| phase);
        for state in ["lost", "absent"] {
            assert!(v.take(attrs(json!({"microphone": state})), None));
            assert_eq!(v.notice(), Some(CallNotice::MicrophoneUnavailable));
            assert_eq!(v.up().map(|(_, phase)| phase), open);
            assert!(v.take(attrs(json!({"microphone": "live"})), None));
            assert_eq!(v.notice(), None);
        }
        assert_eq!(v.take_end(), None);
    }

    /// One session from the first state of a call to its end; the next call
    /// is another session. Partial updates keep the rest.
    #[test]
    fn a_call_is_one_session_from_start_to_idle() {
        let mut v = CallView::default();
        assert!(v.take(attrs(json!({"callState": "connecting", "busy": false, "paused": false})), None));
        assert_eq!(v.up(), Some(("wifedive-1", Phase::Connecting)));
        assert!(v.take(attrs(json!({"callState": "open"})), None));
        assert!(v.take(attrs(json!({"busy": true})), None));
        assert_eq!(v.up(), Some(("wifedive-1", Phase::Working)));
        assert!(!v.take(attrs(json!({"busy": true})), None), "nothing changed");
        assert!(v.take(attrs(json!({"callState": "idle", "busy": false})), None));
        assert_eq!(v.up(), None);
        v.take(attrs(json!({"callState": "connecting"})), None);
        assert_eq!(v.up(), Some(("wifedive-2", Phase::Connecting)));
        assert_eq!(v.seen(), 6);
    }

    /// A message's answer is older than an update that came after it was
    /// asked: it is dropped then, kept otherwise.
    #[test]
    fn an_answer_older_than_an_update_is_dropped() {
        let mut v = CallView::default();
        let asked = v.seen();
        assert!(v.take(attrs(json!({"callState": "open"})), None));
        assert!(!v.take(attrs(json!({"callState": "connecting"})), Some(asked)), "stale");
        assert_eq!(v.up(), Some(("wifedive-1", Phase::Listening)));
        assert!(v.take(attrs(json!({"callState": "idle"})), Some(v.seen())), "current");
        assert_eq!(v.up(), None);
    }
}
