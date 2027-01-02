//! How a run ends: the device first, then what must be kept, then the last report, in time.
//!
//! A container that is told to stop has ten seconds, and any step here can hang on a network. So each
//! runs on a thread of its own and is waited for only so long: less once the container is told to
//! stop, which can happen at any point of an ordinary end too.

use std::sync::Arc;
use std::sync::mpsc::channel;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use portos_cloud::agent_runs::{Exit, RunStatus};

use droid_devices::Robot as _;
use droid_sound::Delivery;
use serde_json::json;

use super::device::Hold;
use super::folder::EventKind;
use super::{End, Run};

/// How long to wait for one step ordinarily and after a stop, subject to the shared deadline.
type Patience = (Duration, Duration);

const HALT: Patience = (Duration::from_secs(12), Duration::from_millis(1500));
/// How often a stop the device did not take is sent again at the end, and after what pause.
const HALT_AGAIN: u32 = 3;
const HALT_PAUSE: Duration = Duration::from_millis(300);
const DOCK: Patience = (Duration::from_secs(90), Duration::from_millis(500));
const HANG_UP: Patience = (Duration::from_secs(10), Duration::from_millis(500));
const SAVE: Patience = (Duration::from_mins(1), Duration::from_millis(2500));
const EVENTS: Patience = (Duration::from_secs(20), Duration::from_millis(500));
const CLEAN_UP: Patience = (Duration::from_secs(20), Duration::from_millis(500));
/// How long after being told to stop the container is left, when there is still something to close.
/// The rest of its ten seconds is for the last lines of the log ([`super::records::Records::finish`]).
const LEAVE: Duration = Duration::from_secs(8);
const REPORT: Patience = (Duration::from_secs(40), Duration::from_secs(3));

/// A stop can arrive before this step or halfway through it. Reserve time for the final report
/// until it is dispatched. After that, cleanup and pending writes share whatever time remains.
fn wait_deadline(started: Instant, (limit, hurried): Patience, stopped: Option<Instant>, report_pending: bool) -> Instant {
    let ordinary = started + limit;
    let Some(stopped) = stopped else { return ordinary };
    let budget = if report_pending { LEAVE.saturating_sub(REPORT.1) } else { LEAVE };
    ordinary.min(started.max(stopped) + hurried).min(stopped + budget)
}

/// Starts `work` on a thread; `None` when that cannot be done.
fn start(name: &str, work: impl FnOnce() + Send + 'static) -> Option<JoinHandle<()>> {
    std::thread::Builder::new()
        .name(name.into())
        .spawn(work)
        .inspect_err(|e| tracing::error!(error = %e, "a thread could not be started"))
        .ok()
}

impl Run<'_> {
    /// Waits until `done`, and says whether it is.
    fn wait(&mut self, patience: Patience, mut done: impl FnMut(&mut Self) -> bool) -> bool {
        let started = Instant::now();
        while !done(self) {
            let deadline = wait_deadline(started, patience, self.stop.stopped_at(), self.reporter.is_some());
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            std::thread::sleep(left.min(Duration::from_millis(5))); // a poll interval inside a deadline loop
        }
        true
    }

    fn wait_for(&mut self, patience: Patience, thread: Option<&JoinHandle<()>>) -> bool {
        self.wait(patience, |_| thread.is_none_or(JoinHandle::is_finished))
    }

    /// Ends the run and reports it.
    pub(super) fn finish(&mut self, end: &End) -> Exit {
        self.retain_viewers(Some(Vec::new()));
        self.say_status(RunStatus::Stopping);
        if let Some(reporter) = &self.reporter {
            // Nobody acts on the answers any more.
            reporter.active(false);
        }
        let mut exit = end.exit.clone();
        let held = self.let_go.take().or_else(|| self.held());
        let halt = self.live.as_ref().and_then(|live| {
            live.slot.hold(Hold::Ending, true);
            if let Some(speech) = &live.speech {
                speech.hush();
            }
            let (app, slot) = (Arc::clone(&live.app), Arc::clone(&live.slot));
            start("droid-halt", move || {
                app.halt();
                let mut again = 0;
                while again < HALT_AGAIN && (slot.homing() || slot.needs_stop()) {
                    std::thread::sleep(HALT_PAUSE);
                    // Not a device on its way home, unless it turns out that it did not go.
                    if slot.needs_stop() {
                        again += 1;
                        if let Err(e) = slot.stop() {
                            tracing::warn!(error = %e, "the device did not take another stop");
                        }
                    }
                }
            })
        });
        if let Some(live) = &self.live {
            // A line that is being drawn belongs to the notebook too.
            live.app.hush("the run is ending");
        }
        if self.talks {
            // At once: it costs money for as long as it is open, and has nothing to write down.
            self.call.end();
        }
        if end.hurry {
            // At the same time: there is none to lose.
            self.save_tabs();
            self.save();
        }
        if !self.wait_for(HALT, halt.as_ref()) {
            tracing::warn!("the device has not answered the stop");
        }
        if end.hurry {
            // What was typed meanwhile.
            self.save_tabs();
        }
        // A previous run or a person taking over can set away_from_dock. Neither
        // grants an audio-only or observation-only visit permission to move.
        if end.dock && !self.model.audio_only() && (!self.model.voice_agent() || self.env.allow_movement) {
            self.dock(&mut exit);
        }
        if !end.hurry {
            // An ended call has written down all it remembers.
            self.end_call();
            self.save_tabs();
            self.save();
        }
        if !self.wait(SAVE, |run| run.keeper.idle()) {
            tracing::warn!("the last save is not written yet");
        }
        // The next run is told of what comes after the save, and no more.
        let [held, music] = held.unwrap_or_default();
        let held = held.map_or_else(String::new, |held| format!(". Until then {held}"));
        self.journal.note(EventKind::StatusChanged, format!("The run ended: {}{held}", exit.message), None);
        if let Some(music) = music {
            self.journal.note(EventKind::StatusChanged, music, None);
        }
        if self.live.as_ref().is_some_and(|live| live.app.making()) {
            self.journal.note(EventKind::StatusChanged, "The app that was being built for you was not finished: ask for it again", None);
        }
        self.write_events();
        self.note_sound();
        self.records.write();
        if end.hurry {
            // The film so far. The last moments are written at the very end, if there is time.
            self.records.cut();
        }
        self.wait(EVENTS, |run| run.keeper.idle());
        if end.hurry {
            self.report(&exit);
            self.clean_up((LEAVE, LEAVE));
            // The final report must not wait on storage. Once it has gone out,
            // give a slow save and the end event queued behind it the remaining
            // cleanup time. Dropping the keeper discards queued writes.
            self.wait((LEAVE, LEAVE), |run| run.keeper.idle() && (!run.talks || run.call.ended()));
        } else {
            // First, so that nothing of this run reaches the device once another may start.
            self.clean_up(CLEAN_UP);
            self.report(&exit);
        }
        exit
    }

    /// Ends the call to the model, and waits for that.
    pub(super) fn end_call(&mut self) {
        self.call.end();
        self.wait(HANG_UP, |run| run.call.ended());
    }

    /// Notes in the trace how the sound went out, and nothing of what it was.
    fn note_sound(&self) {
        let Some(live) = &self.live else { return };
        let Delivery { frames, late_frames, cut_off, longest_stall } = live.slot.delivery();
        let stall = u64::try_from(longest_stall.as_millis()).unwrap_or(u64::MAX);
        self.records
            .trace()
            .row("speaker", json!({ "frames": frames, "late_frames": late_frames, "cut_off": cut_off, "longest_stall_ms": stall }));
    }

    /// Sends the device to its dock, unless it is there or a person who has taken over keeps it.
    fn dock(&mut self, exit: &mut Exit) {
        let Some(slot) = self.live.as_ref().filter(|live| !self.paused && live.slot.away()).map(|live| Arc::clone(&live.slot)) else {
            return;
        };
        let (tell, told) = channel();
        let thread = start("droid-dock", move || {
            let _ = tell.send(slot.dock());
        });
        self.wait_for(DOCK, thread.as_ref());
        match told.try_recv() {
            Ok(Ok(())) => exit.message.push_str(". It is on its way back to its dock"),
            failed => {
                if let Ok(Err(e)) = failed {
                    tracing::warn!(error = %e, "the device could not be sent to its dock");
                }
                exit.message.push_str(". It could not be sent back to its dock");
                self.journal.note(EventKind::Error, "The device could not be sent back to its dock", None);
            }
        }
    }

    fn clean_up(&mut self, patience: Patience) {
        self.call.end();
        let (live, device, microphone, eyes) = (self.live.take(), self.camera.take(), self.hearing.stop(), self.eyes.take());
        // A person who has taken over goes on driving.
        let theirs = self.paused && live.as_ref().is_none_or(|live| !live.slot.may_move());
        let thread = start("droid-clean-up", move || {
            drop((microphone, eyes));
            if let Some(live) = live {
                if theirs {
                    live.slot.disown();
                }
                live.app.stop();
            }
            match device {
                Some(device) if theirs => device.let_go(),
                Some(device) => device.close(),
                None => {}
            }
        });
        self.wait_for(patience, thread.as_ref());
        // What was sent to the device since.
        self.write_events();
        self.wait(EVENTS, |run| run.keeper.idle());
    }

    fn report(&mut self, exit: &Exit) {
        let Some(reporter) = self.reporter.take() else { return };
        let exit = exit.clone();
        let thread = start("droid-last-report", move || reporter.exited(exit));
        self.wait_for(REPORT, thread.as_ref());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stop_during_a_wait_can_only_shorten_it() {
        let start = Instant::now();
        let ordinary = start + HALT.0;
        assert_eq!(wait_deadline(start, HALT, None, true), ordinary);
        let stopped = start + Duration::from_secs(1);
        assert_eq!(wait_deadline(start, HALT, Some(stopped), true), stopped + HALT.1);
        assert_eq!(wait_deadline(start, HALT, ordinary.checked_sub(Duration::from_millis(1)), true), ordinary);
    }

    #[test]
    fn a_late_save_leaves_time_for_the_report_and_cleanup_cannot_restart_the_clock() {
        let stopped = Instant::now();
        let deadline = stopped + LEAVE;
        let latest_report = deadline.checked_sub(REPORT.1).unwrap();
        let last_moment = Duration::from_millis(10);
        assert_eq!(wait_deadline(latest_report.checked_sub(last_moment).unwrap(), SAVE, Some(stopped), true), latest_report);
        assert_eq!(wait_deadline(latest_report, REPORT, Some(stopped), false), deadline);
        assert_eq!(wait_deadline(deadline.checked_sub(last_moment).unwrap(), CLEAN_UP, Some(stopped), false), deadline);
        assert_eq!(wait_deadline(deadline + last_moment, EVENTS, Some(stopped), false), deadline);
    }
}
