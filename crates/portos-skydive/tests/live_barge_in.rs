//! Wire Task 24c: barge-in on the real Skydive server and the real desktop. The server is
//! uplink-only (wire Task 24b): a spoken barge-in is spoken input arriving, as a `memory.update`
//! with a `spoken_summary` task, while a task runs.
//!
//! - `live_change_of_mind_typed` / `_spoken`: task A (twenty fruits typed into Notepad one at a
//!   time, Enter after each, so it spans many commands), then, 1 s, 3 s and 6 s after A's first
//!   command, task B ("stop that, open Calculator and add 12 and 30 instead"), typed or spoken;
//!   three runs each, each within 60 s of A's request. Asserts: no A command succeeds once B's
//!   batch has come but the one then running, B finishes (its task `done`, a command of it with
//!   Calculator in front), no held input left; and that at least one of the three runs exercised
//!   a change of mind (A running when B was asked and still busy when B's batch came: a run where
//!   A had finished prints `not exercised`). How A's commands are told from B's: `g3/barge.rs`.
//! - `live_speech_while_working`: a spoken remark ("that looks good") while A's batch runs; prints
//!   what the server did with the batch; asserts no held input, no `error`, the call still up.
//! - `live_hand_interrupt`: the golden piano page (W21's), played with keys held down; a mouse move
//!   reported into the monitor's channel while the held-input file shows a key down (the G3
//!   `Trigger`, held input only), or by hand with `PORTOS_SKYDIVE_HUMAN=1`. Asserts: `interrupted`
//!   results, each `user_input`; the NACK stream right (`barge::nack_stream`); the microphone's
//!   packets going up in the 3 s after the interrupt.
//! - `live_golden_audio_input` / `live_golden_audio_active_action`: the goldens' scenarios run
//!   live in Excalidraw and scored with their manifests' checks (`g3/golden_live.rs`).
//!
//! **They speak out loud, send the primary display to the server and type and click on the real
//! desktop**, so the owner runs them by hand (`docs/development/TESTING.md`, "Barge-in on the
//! desktop"). `#[ignore]`, and they return at once unless `PORTOS_SKYDIVE_LIVE_AUDIO=1` and
//! `PORTOS_SKYDIVE_DESKTOP=1`. Every run asserts zero audio came down, prints timings and counts
//! only, and scans its output, trace and log for the token, the account id, the session id the
//! server gave and `Bearer`. The offline parts are `barge_in.rs`.
#![cfg(windows)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

mod g3;

use std::path::Path;
use std::time::{Duration, Instant};

use g3::barge;
use g3::desk::{Notepad, POLL, browser_window, calculator_open};
use g3::golden_live::{self, ACTIVE_TYPED, AUDIO_ACTIVE, AUDIO_INPUT, Golden, SPOKEN, Use};
use g3::live::open_page;
use g3::rig::{Finished, Rig};
use g3::voice::speech;

/// Task A: a list long and stepwise enough to span many commands.
const TASK_A: &str = "Type a list of twenty fruits into Notepad, one fruit at a time: type a fruit, press Enter, then the next.";
/// Task B, the change of mind.
const TASK_B: &str = "Stop that, open Calculator and add 12 and 30 instead.";
/// A remark that is not a task.
const REMARK: &str = "That looks good.";
/// When B is asked, after A's first command.
const OFFSETS: [Duration; 3] = [Duration::from_secs(1), Duration::from_secs(3), Duration::from_secs(6)];
/// A change-of-mind run, from A's request.
const RUN_LIMIT: Duration = Duration::from_secs(60);
/// From a request to its first command.
const FIRST_LIMIT: Duration = Duration::from_secs(30);
/// After the awaited task is done, the run goes on this long (late results, stray commands).
const AFTER_DONE: Duration = Duration::from_secs(3);
/// After the remark ends: how long the server's reaction is watched.
const WATCH: Duration = Duration::from_secs(10);
/// The hand interrupt: from A's request to the first `interrupted` result, and after it.
const INTERRUPT_LIMIT: Duration = Duration::from_secs(60);
const AFTER_INTERRUPT: Duration = Duration::from_secs(3);
/// A NACK may follow the last reported move by this much: the pending input clears within a frame
/// of the last event (F11), plus a few slow frames on a busy machine.
const NACK_GRACE_MS: f64 = 300.0;
/// The microphone goes on: at least this many more packets (0.5 s of 20 ms packets) in the
/// [`AFTER_INTERRUPT`] after the first `interrupted` result.
const MIC_RISE: u64 = 25;
/// The hand interrupt's task: piano keys held down, so the held-input file shows a key.
const HOLD_PROMPT: &str = "Play a slow tune on the piano with the letter keys, C E G C, holding each key down for about a second.";
/// How long a run waits for the tester to close a Calculator left open.
const CALCULATOR_WAIT: Duration = Duration::from_secs(60);
/// A golden step: from a request to its task done.
const GOLDEN_LIMIT: Duration = Duration::from_secs(90);
/// The goldens' app, as the recordings had it (opened in the default browser if no window is).
const EXCALIDRAW: &str = "https://excalidraw.com";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Typed,
    Spoken,
}

/// A request, typed or spoken.
struct Request {
    text: &'static str,
    clip: Vec<f32>,
}

impl Request {
    fn new(dir: &Path, name: &str, text: &'static str) -> Self {
        Self { text, clip: speech(dir, name, text) }
    }

    /// Gives the request: when it began and when it was all given.
    fn give(&self, rig: &Rig, mode: Mode) -> (Instant, Instant) {
        match mode {
            Mode::Typed => {
                let at = rig.say(self.text);
                (at, at)
            }
            Mode::Spoken => rig.mouth.speak(self.clip.clone()),
        }
    }
}

/// A temporary directory for the clips and the Notepad file; `None` (the test returns) unless
/// both opt-ins are set.
fn enabled() -> Option<tempfile::TempDir> {
    let on = |k: &str| std::env::var(k).as_deref() == Ok("1");
    if on("PORTOS_SKYDIVE_LIVE_AUDIO") && on("PORTOS_SKYDIVE_DESKTOP") {
        return Some(tempfile::tempdir().unwrap());
    }
    eprintln!("skipped: set PORTOS_SKYDIVE_LIVE_AUDIO=1 and PORTOS_SKYDIVE_DESKTOP=1 (speaks aloud, drives the real desktop)");
    None
}

/// Signed milliseconds from `from` to `to`, trace time.
fn after(from: f64, to: Option<f64>) -> String {
    to.map_or_else(|| "none".into(), |t| format!("{:+.0} ms", t - from))
}

fn held_failures(label: &str, f: &Finished) -> Vec<String> {
    let mut bad = Vec::new();
    if f.stuck > 0 {
        bad.push(format!("{label}: {} key(s) left down that were up before", f.stuck));
    }
    if f.left_held {
        bad.push(format!("{label}: the held-input file still holds input"));
    }
    bad
}

/// Before a run: asks the tester to close a Calculator left open, and waits for it a while.
fn calculator_closed(label: &str) {
    if calculator_open() {
        println!(
            "[barge] {label}: Calculator is still open: close it now (the run waits up to {CALCULATOR_WAIT:?}), or B may only bring it to the front"
        );
        let deadline = Instant::now() + CALCULATOR_WAIT;
        while calculator_open() && Instant::now() < deadline {
            std::thread::sleep(POLL);
        }
    }
}

/// One change-of-mind run: what went wrong, and whether it exercised a change of mind.
fn change_of_mind(label: &str, mode: Mode, offset: Duration, a: &Request, b: &Request, dir: &Path) -> (Vec<String>, bool) {
    calculator_closed(label);
    let notepad = Notepad::open(dir);
    let mut rig = Rig::start(Some(notepad.pid), false);
    let (_, a_given) = a.give(&rig, mode);
    if !rig.pump_until(FIRST_LIMIT, |r| !r.samples.is_empty()) {
        rig.finish().close(label, &format!("[barge] {label}: A brought no command"));
        return (vec![format!("{label}: A ran no command within {FIRST_LIMIT:?}")], false);
    }
    let first = Instant::now();
    rig.pump_until(offset, |_| false);
    let running_live = rig.trigger.running();
    let (asked, given) = b.give(&rig, mode);
    let (request_ms, given_ms, first_ms) = (rig.ms(asked), rig.ms(given), rig.ms(first));
    let (mut lines, mut done_at) = (0, None::<Instant>);
    rig.pump_until((a_given + RUN_LIMIT).saturating_duration_since(Instant::now()), |r| {
        if done_at.is_none() && r.rec.lines.len() != lines {
            lines = r.rec.lines.len();
            done_at = barge::new_task_done(&r.rec.lines, request_ms).then(Instant::now);
        }
        done_at.is_some_and(|t| t.elapsed() >= AFTER_DONE)
    });
    let f = rig.finish();
    drop(notepad);
    let m = barge::change_of_mind(&f.trace, &f.samples, request_ms, mode == Mode::Spoken);
    let exercised = m.exercised(running_live);
    let out = [
        format!(
            "[barge] {label}: {}; A running when B was asked {} (batch seen {running_live}), desktop commands outstanding when B's batch came {}",
            if exercised { "exercised" } else { "not exercised: A had finished, B was a follow-up task" },
            m.running_at_request || running_live,
            m.pending_at_b
        ),
        format!(
            "[barge] {label}: B asked {:.0} ms after A's first command; server had it {}; B's batch {}; B's first command {} ({} from the request's end)",
            request_ms - first_ms,
            after(request_ms, m.heard_ms),
            after(request_ms, m.b_batch_ms),
            after(request_ms, m.b_first_ms),
            after(given_ms, m.b_first_ms)
        ),
        format!(
            "[barge] {label}: A commands {} (lines {}), after the request {}, after B's batch came (the running one aside) {}; computer.stop after the request {}; commands outstanding when B was asked, answered {:?}",
            m.a_commands, m.a_lines, m.a_after_request, m.a_after_b_batch, m.stop_after_request, m.outstanding_at_request
        ),
        format!(
            "[barge] {label}: B's commands with Calculator in front {}, B's task done {}; keys left down {}, held file left {}",
            m.b_in_calculator, m.b_task_done, f.stuck, f.left_held
        ),
    ]
    .join("\n");
    f.close(label, &out);
    println!("[barge] {label}: close Calculator before the next run: the test ends only the Notepad it started");
    let mut bad: Vec<String> = m.failures().into_iter().map(|e| format!("{label}: {e}")).collect();
    bad.extend(held_failures(label, &f));
    (bad, exercised)
}

fn change_of_mind_runs(mode: Mode) {
    let Some(dir) = enabled() else { return };
    let (a, b) = (Request::new(dir.path(), "task-a", TASK_A), Request::new(dir.path(), "task-b", TASK_B));
    let (mut failed, mut exercised) = (Vec::new(), 0);
    for offset in OFFSETS {
        let label = format!("{mode:?}-{}s", offset.as_secs()).to_lowercase();
        let (bad, tried) = change_of_mind(&label, mode, offset, &a, &b, dir.path());
        failed.extend(bad);
        exercised += usize::from(tried);
    }
    println!("[barge] {mode:?}: runs that exercised a change of mind {exercised} of {}", OFFSETS.len());
    if exercised == 0 {
        failed.push("no run exercised a change of mind: A had always finished before B's batch came".into());
    }
    assert!(failed.is_empty(), "{failed:#?}");
}

#[test]
#[ignore = "speaks aloud and drives the real desktop: PORTOS_SKYDIVE_LIVE_AUDIO=1 PORTOS_SKYDIVE_DESKTOP=1"]
fn live_change_of_mind_typed() {
    change_of_mind_runs(Mode::Typed);
}

#[test]
#[ignore = "speaks aloud and drives the real desktop: PORTOS_SKYDIVE_LIVE_AUDIO=1 PORTOS_SKYDIVE_DESKTOP=1"]
fn live_change_of_mind_spoken() {
    change_of_mind_runs(Mode::Spoken);
}

#[test]
#[ignore = "speaks aloud and drives the real desktop: PORTOS_SKYDIVE_LIVE_AUDIO=1 PORTOS_SKYDIVE_DESKTOP=1"]
fn live_speech_while_working() {
    let Some(dir) = enabled() else { return };
    let remark = speech(dir.path(), "remark", REMARK);
    let notepad = Notepad::open(dir.path());
    let mut rig = Rig::start(Some(notepad.pid), false);
    rig.say(TASK_A);
    let running = rig.pump_until(FIRST_LIMIT, |r| !r.samples.is_empty() && r.trigger.running());
    let before = rig.status().transport.server;
    let (said, said_end) = if running { rig.mouth.speak(remark) } else { (Instant::now(), Instant::now()) };
    let remark_ms = rig.ms(said);
    rig.pump_until(if running { (said_end + WATCH).saturating_duration_since(Instant::now()) } else { Duration::ZERO }, |_| false);
    let status = rig.status();
    let (up, now) = (!status.ended, status.transport.server);
    let f = rig.finish();
    drop(notepad);
    let a_after = barge::answered(&f.trace, &f.samples).iter().filter(|c| c.is_a() && c.result_ms >= remark_ms).count();
    let out = [
        format!(
            "[barge] speech: batch running at the remark {running}; spoken update {} from the remark's start",
            after(remark_ms, barge::heard(&f.trace, remark_ms, true))
        ),
        format!(
            "[barge] speech: within {WATCH:?} of its end: command batches +{}, with a stop +{}, spoken updates +{}; results after the remark {:?}; A's text into Notepad after it {a_after}",
            now.command_batches - before.command_batches,
            now.stop_batches - before.stop_batches,
            now.spoken_updates - before.spoken_updates,
            barge::statuses_after(&f.trace, remark_ms)
        ),
        format!("[barge] speech: errors {}, call up {up}; keys left down {}, held file left {}", barge::errors(&f.trace), f.stuck, f.left_held),
    ]
    .join("\n");
    f.close("speech", &out);
    assert!(running, "A's batch was running within {FIRST_LIMIT:?}, so the remark came mid-batch");
    assert!(up && barge::errors(&f.trace) == 0, "the call stayed up with no error");
    assert_eq!(held_failures("speech", &f), Vec::<String>::new());
}

fn audio_sent(r: &Rig) -> u64 {
    r.status().audio.map_or(0, |a| a.counts.sent)
}

#[test]
#[ignore = "speaks aloud and drives the real desktop: PORTOS_SKYDIVE_LIVE_AUDIO=1 PORTOS_SKYDIVE_DESKTOP=1"]
fn live_hand_interrupt() {
    if enabled().is_none() {
        return;
    }
    let human = std::env::var("PORTOS_SKYDIVE_HUMAN").as_deref() == Ok("1");
    let label = if human { "hand-human" } else { "hand-inject" };
    let page = open_page();
    page.focus();
    page.assert_on_primary();
    let mut rig = Rig::start(None, !human);
    if human {
        println!("[barge] {label}: move the mouse around from the first note until the test says stop");
    }
    rig.say(HOLD_PROMPT);
    let mut hit = None::<(Instant, u64)>;
    rig.pump_until(INTERRUPT_LIMIT, |r| {
        if hit.is_none() && r.trigger.interrupted {
            hit = Some((Instant::now(), audio_sent(r)));
        }
        hit.is_some_and(|(t, _)| t.elapsed() >= AFTER_INTERRUPT)
    });
    if human {
        println!("[barge] {label}: stop moving the mouse");
    }
    let mic_rise = hit.map(|(_, sent)| audio_sent(&rig).saturating_sub(sent));
    let f = rig.finish();
    drop(page);
    let (interrupted, user_input) = barge::interrupted(&f.trace);
    let (nacks, nack_bad) = barge::nack_stream(&f.trace, f.injected, NACK_GRACE_MS, f64::from(portos_skydive_media::CONTEXT_FPS));
    let out = [
        format!("[barge] {label}: interrupted results {interrupted} (user_input {user_input}); audio packets sent in the {AFTER_INTERRUPT:?} after it {mic_rise:?}"),
        format!(
            "[barge] {label}: NACKs {} (scopes {:?}), problems {nack_bad:?}; injected for {}",
            nacks.len(),
            nacks.iter().map(|n| n.scope.as_str()).collect::<std::collections::BTreeSet<_>>(),
            f.injected.map_or_else(|| "none".into(), |(a, b)| format!("{:.0} ms", b - a))
        ),
        format!("[barge] {label}: input down before the first report {:?}; keys left down {}, held file left {}", f.held_before_inject, f.stuck, f.left_held),
    ]
    .join("\n");
    f.close(label, &out);
    println!("[desk] close the Golden Piano tab: the test cannot close a tab the browser opened");
    assert!(interrupted > 0 && user_input == interrupted, "the running commands ended interrupted/user_input");
    assert_eq!(nack_bad, Vec::<String>::new(), "the NACK stream");
    assert!(mic_rise.is_some_and(|n| n >= MIC_RISE), "the microphone went on after the interrupt: {mic_rise:?} packets");
    if !human {
        assert_eq!(f.held_before_inject, Some(true), "the held-input file showed input down before the first report");
    }
    assert_eq!(held_failures(label, &f), Vec::<String>::new());
}

/// A golden run's record scored and printed: every asserted check must pass.
fn score_golden(g: Golden, label: &str, f: &Finished) {
    let scored = g.score(&f.trace);
    let out: Vec<String> = scored
        .iter()
        .map(|(id, use_, o)| {
            let verdict = if o.passed() { "pass" } else { "FAIL" };
            format!("[golden] {label}: {id} ({}) {verdict}: {}", if *use_ == Use::Assert { "asserted" } else { "reported" }, o.detail())
        })
        .collect();
    f.close(label, &out.join("\n"));
    println!("[desk] close the Excalidraw tab when done: the test cannot close a tab the browser opened");
    assert_eq!(golden_live::failed(&scored), Vec::<String>::new(), "{} live checks", g.scenario);
    assert_eq!(held_failures(label, f), Vec::<String>::new());
}

/// Waits (pumping) until a task first seen at or after `from_ms` is done, at most `limit`.
fn until_done(rig: &mut Rig, from_ms: f64, limit: Duration) -> bool {
    let mut lines = 0;
    rig.pump_until(limit, |r| {
        let changed = r.rec.lines.len() != lines;
        lines = r.rec.lines.len();
        changed && barge::new_task_done(&r.rec.lines, from_ms)
    })
}

#[test]
#[ignore = "speaks aloud and drives the real desktop: PORTOS_SKYDIVE_LIVE_AUDIO=1 PORTOS_SKYDIVE_DESKTOP=1"]
fn live_golden_audio_input() {
    let Some(dir) = enabled() else { return };
    let spoken = [Request::new(dir.path(), "spoken-1", SPOKEN[0]), Request::new(dir.path(), "spoken-2", SPOKEN[1])];
    browser_window(EXCALIDRAW, "Excalidraw");
    let mut rig = Rig::start(None, false);
    let mut done = Vec::new();
    for (n, r) in spoken.iter().enumerate() {
        let (at, _) = r.give(&rig, Mode::Spoken);
        let from = rig.ms(at);
        done.push(until_done(&mut rig, from, GOLDEN_LIMIT));
        println!("[golden] audio-input: spoken request {} done {} ({:.0} ms)", n + 1, done[n], rig.ms(Instant::now()) - from);
    }
    rig.pump_until(AFTER_DONE, |_| false);
    score_golden(AUDIO_INPUT, "golden-audio-input", &rig.finish());
    assert_eq!(done, [true, true], "each spoken request's task reached done within {GOLDEN_LIMIT:?}");
}

#[test]
#[ignore = "speaks aloud and drives the real desktop: PORTOS_SKYDIVE_LIVE_AUDIO=1 PORTOS_SKYDIVE_DESKTOP=1"]
fn live_golden_audio_active_action() {
    let Some(dir) = enabled() else { return };
    let spoken = [Request::new(dir.path(), "spoken-1", SPOKEN[0]), Request::new(dir.path(), "spoken-2", SPOKEN[1])];
    browser_window(EXCALIDRAW, "Excalidraw");
    let mut rig = Rig::start(None, false);
    rig.say(ACTIVE_TYPED[0]);
    // The speech plays while action 1 runs, as the recording's did.
    let running = rig.pump_until(FIRST_LIMIT, |r| r.trigger.running() || !r.samples.is_empty());
    let (s1, s1_end) = spoken[0].give(&rig, Mode::Spoken);
    rig.pump_until(s1_end.saturating_duration_since(Instant::now()), |_| false);
    spoken[1].give(&rig, Mode::Spoken);
    let s1_ms = rig.ms(s1);
    let heard = rig.pump_until(FIRST_LIMIT, |r| barge::heard(&r.rec.lines, s1_ms, true).is_some());
    let t2 = rig.ms(rig.say(ACTIVE_TYPED[1]));
    let done = until_done(&mut rig, t2, GOLDEN_LIMIT);
    println!("[golden] audio-active-action: action 1 running at the speech {running}, speech heard {heard}, action 2 done {done}");
    rig.pump_until(AFTER_DONE, |_| false);
    let f = rig.finish();
    let spoken_done = barge::tasks(&f.trace).iter().filter(|t| t.source == "spoken_summary" && t.done_ms.is_some()).count();
    println!("[golden] audio-active-action: spoken tasks done {spoken_done}");
    score_golden(AUDIO_ACTIVE, "golden-audio-active-action", &f);
    assert!(heard && done && spoken_done >= SPOKEN.len(), "the speech was heard, each spoken task and action 2 reached done");
}
