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

/// How long a step is waited for: ordinarily, and once the container has been told to stop. The
/// short ones add up to less than its ten seconds.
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

/// Starts `work` on a thread; `None` when that cannot be done.
fn start(name: &str, work: impl FnOnce() + Send + 'static) -> Option<JoinHandle<()>> {
    std::thread::Builder::new()
        .name(name.into())
        .spawn(work)
        .inspect_err(|e| tracing::error!(error = %e, "a thread could not be started"))
        .ok()
}

impl Run<'_> {
    /// When the container was told to stop, as far as this run noticed.
    fn told_to_stop(&self) -> Option<Instant> {
        self.records.told_to_stop(&self.stop)
    }

    /// Waits until `done`, and says whether it is.
    fn wait(&mut self, (limit, hurried): Patience, mut done: impl FnMut(&mut Self) -> bool) -> bool {
        let started = Instant::now();
        let mut hurried_since = None;
        while !done(self) {
            let hurry = self.told_to_stop().is_some() && hurried_since.get_or_insert_with(Instant::now).elapsed() >= hurried;
            if hurry || started.elapsed() >= limit {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5)); // a poll interval inside a deadline loop
        }
        true
    }

    fn wait_for(&mut self, patience: Patience, thread: Option<&JoinHandle<()>>) -> bool {
        self.wait(patience, |_| thread.is_none_or(JoinHandle::is_finished))
    }

    /// Ends the run and reports it.
    pub(super) fn finish(&mut self, end: &End) -> Exit {
        self.told_to_stop();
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
            let left = self.told_to_stop().map_or(LEAVE, |since| LEAVE.saturating_sub(since.elapsed()));
            self.clean_up((left, left));
            // The final report must not wait on storage. Once it has gone out,
            // give a slow save and the end event queued behind it the remaining
            // cleanup time. Dropping the keeper discards queued writes.
            let left = self.told_to_stop().map_or(LEAVE, |since| LEAVE.saturating_sub(since.elapsed()));
            self.wait((left, left), |run| run.keeper.idle() && (!run.talks || run.call.ended()));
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
