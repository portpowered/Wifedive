//! Wire Task 23, demo D1 live (Windows): Facebook Marketplace in the owner's own browser, where the
//! owner is already signed in, searched for "Echo Show 2" by the real model on the real desktop,
//! one line per listing typed into a Notepad the test opened. `live_marketplace.rs` calls it.
//!
//! The run, in order: no Notepad may be open; the test opens [`MARKETPLACE_URL`] in the default
//! browser and refuses to go on if the page is a Facebook sign-in page, or not Marketplace (it
//! never signs in, never opens a sign-in page, never types a password or code); it opens its own
//! Notepad on `marketplace.txt` in the run's temporary directory; it prints what the read-only
//! guard does and cannot do, and waits for the owner to press Enter in the console; it installs
//! the sink's veto (`portos_skydive_session::edge::veto`: outside the Notepad's main window, a text chunk
//! other than [`SEARCH_TERM`], a key other than the navigation keys, or Enter not right after the
//! term, is refused before it is sent), starts the call ([`super::rig::Rig`]: primary display, real
//! input and hooks, the silent voice up), types [`PROMPT`] and watches every pump step. The call
//! ends at the first of: a trip (the veto refused something, the tap dropped a text, the browser
//! or the window in front shows a sign-in, Messenger or checkout page, or the trace guard
//! [`super::readonly::Watcher`] refuses a command: a reported mouse move interrupts what runs,
//! then the call stops and lets go of what it held), 10 distinct listings on complete lines of
//! the Notepad (as the veto recorded them going out), the task done (3 s more), the session
//! ending, or [`CAP`]. Then Notepad's text is saved to its own file (nowhere else),
//! Notepad is ended (the test started it), the text is scored ([`super::listings::score`]) and the
//! parsed lines are printed for the owner, who is asked whether they match the page.
//!
//! **Prints counts, timings, the command mix, the guard's verdict and the parsed lines only**:
//! never a window title, an account name or the page's text. The trace (golden format) holds the
//! model's commands, so the lines typed and what the server said; it is written only to
//! `target/tmp/marketplace-<pid>/`, after the leak scan of [`super::desk::scan`].

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use portos_skydive_session::edge::transport::tap;
use portos_skydive_session::edge::veto::{self, Rules};
use portos_windows_desktop::WindowHandle;
use serde_json::{Value, json};

use super::barge::{Front, new_task_done};
use super::desk::{Notepad, SETUP, assert_on_primary, focus, logs, notepad_windows, scan, wait_until};
use super::listings::{
    MIN_LISTINGS, Score, command_mix, complete_lines, complete_listings, first_command_ms, first_notepad_ms, notepad_text, score,
};
use super::readonly::{MARKETPLACE_URL, PROMPT, Page, SEARCH_TERM, TERM_USES, Trip, Watcher, Where, forbidden_page, page_kind};
use super::rig::{Finished, Rig};
use super::{result_statuses, timing};

/// The session's cap, from the request.
pub const CAP: Duration = Duration::from_secs(600);
/// After the task is done, the run goes on this long (late results).
const AFTER_DONE: Duration = Duration::from_secs(3);
/// The Notepad's file, in the run's temporary directory.
const NOTEPAD_FILE: &str = "marketplace.txt";
/// What the browser window is called in what the test prints.
const BROWSER: &str = "Facebook Marketplace";

/// Why the call ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum End {
    /// The Notepad had [`MIN_LISTINGS`] complete lines.
    Lines,
    TaskDone,
    /// The session ended by itself.
    Ended,
    /// The read-only guard stopped it.
    Tripped,
    Cap,
}

/// What a run gives back for the assertions.
pub struct Outcome {
    pub end: End,
    pub trip: Option<Trip>,
    pub score: Score,
    /// Notepad's text was saved and read back (else the text typed, from the trace, was scored).
    pub saved: bool,
    /// The owner said the printed lines match the page.
    pub owner_agrees: bool,
    pub stuck: usize,
    pub left_held: bool,
    pub dropped: u64,
}

/// Writes `text` to the console past the test harness's capture (so it shows without
/// `--nocapture`) and reads one line typed back; `None` when there is no console to read.
fn ask(text: &str) -> Option<String> {
    let mut err = std::io::stderr().lock();
    let _ = writeln!(err, "{text}");
    let _ = err.flush();
    drop(err);
    let mut line = String::new();
    match std::io::stdin().read_line(&mut line) {
        Ok(0) | Err(_) => None,
        Ok(_) => Some(line.trim().to_owned()),
    }
}

/// Opens Marketplace in the default browser and finds its window: the one in front if it shows a
/// Facebook page, else the first that does. Refuses a sign-in page.
fn marketplace_window() -> WindowHandle {
    println!("[market] opening Facebook Marketplace in the default browser");
    portos_windows_desktop::open_url(None, MARKETPLACE_URL).unwrap();
    let mut found = None::<(WindowHandle, Page)>;
    wait_until("a browser window showing Facebook", SETUP, || {
        let shown: Vec<_> = portos_windows_desktop::top_level_windows()
            .unwrap_or_default()
            .into_iter()
            .map(|w| (w.handle, page_kind(&w.title)))
            .filter(|(_, p)| *p != Page::Other)
            .collect();
        let front = portos_windows_desktop::foreground();
        found = shown.iter().find(|(h, _)| Some(*h) == front).or_else(|| shown.first()).copied();
        found.is_some()
    });
    let (window, page) = found.unwrap();
    assert!(page != Page::Login, "the browser shows a Facebook sign-in page: sign in yourself in that browser, then run the test again");
    window
}

/// Fails unless `window` shows Marketplace now (the owner may have moved on while reading).
fn still_marketplace(window: WindowHandle) {
    let page = portos_windows_desktop::window_info(window).map_or(Page::Other, |w| page_kind(&w.title));
    assert!(page != Page::Login, "the browser shows a Facebook sign-in page: sign in yourself in that browser, then run the test again");
    assert!(page == Page::Marketplace, "the browser window does not show Facebook Marketplace: open {MARKETPLACE_URL} in it and run again");
}

/// Says what the guard does and cannot do, and waits for Enter.
fn confirm_start() {
    let text = [
        "[market] READ ONLY. The model will search Facebook Marketplace for \"Echo Show 2\" in your signed-in browser and type one line per listing into the Notepad the test opened.".to_owned(),
        format!("[market] Outside that Notepad's main window, the test refuses before it is sent anything typed but \"{SEARCH_TERM}\" (at most {TERM_USES} times, Enter right after it) and any key but the arrows, Page Up/Down, Home/End, Tab and Escape, and stops the call. It also stops on a sign-in, Messenger or checkout page."),
        "[market] Nothing can stop a SINGLE CLICK before it lands: Message, Make offer, Buy now, Save, Share, Follow or a Send button. You are the backstop: watch the whole run. Moving the mouse is the fastest stop (it interrupts what runs at once); then press Ctrl+C in this console.".to_owned(),
        format!("[market] The call ends after {MIN_LISTINGS} listings, when the task is done, or after {} minutes. Place Notepad and the browser side by side on the primary display, keep your hands off the mouse and keyboard during the run, and press Enter here to start (Ctrl+C cancels).", CAP.as_secs() / 60),
    ]
    .join("\n");
    assert!(ask(&text).is_some(), "the owner did not press Enter: run the test from a console");
}

/// The guards and the stop conditions, fed from the rig's pump.
struct Watch {
    /// The sink's veto: what refuses a key before it is sent, and the record of the Notepad's text.
    veto: veto::Installed,
    browser: WindowHandle,
    watcher: Watcher,
    seen: usize,
    said_ms: f64,
    trip: Option<Trip>,
    end: End,
    done_at: Option<Instant>,
}

/// A stop that is not one command's.
fn trip(kind: &str, why: &'static str) -> Trip {
    Trip { kind: kind.to_owned(), why, chars: None }
}

/// Why the browser window, or the window in front, shows a page the run must not be on.
fn page_trip(browser: WindowHandle) -> Option<&'static str> {
    [Some(browser), portos_windows_desktop::foreground()]
        .into_iter()
        .flatten()
        .filter_map(portos_windows_desktop::window_info)
        .find_map(|w| forbidden_page(page_kind(&w.title)))
}

impl Watch {
    /// What was in front when `l` was taken in: for a result line, the rig's sample at it.
    fn front(r: &Rig, l: &Value) -> Front {
        let at = l["dt_ms"].as_f64();
        let sample = r.samples.iter().rev().find(|(t, _)| Some(*t) == at).map(|(_, f)| *f);
        match sample {
            Some(f) if l["type"] == "computer.command.results" => f,
            _ => r.front_now(),
        }
    }

    /// The first trip: the sink refused a key, the tap lost a text, a forbidden page, or a
    /// command the trace guard refuses.
    fn tripped(&mut self, r: &Rig) -> Option<Trip> {
        if let Some(why) = self.veto.tripped() {
            return Some(trip("sink veto", why));
        }
        if tap::dropped() > 0 {
            return Some(trip("tap", "the tap dropped a text, so the guard cannot see every command"));
        }
        if let Some(why) = page_trip(self.browser) {
            return Some(trip("page", why));
        }
        for l in &r.rec.lines[self.seen..] {
            if let Err(t) = self.watcher.line(l, Where::from(Self::front(r, l))) {
                return Some(t);
            }
        }
        self.seen = r.rec.lines.len();
        None
    }

    /// One pump step: true to end the call.
    fn step(&mut self, r: &Rig) -> bool {
        if let Some(t) = self.tripped(r) {
            // Interrupt what runs now; the caller stops the call next.
            if !r.interrupt() {
                println!("[market] the interrupt was not delivered (hooks not running, or their channel full); stopping the call");
            }
            (self.trip, self.end) = (Some(t), End::Tripped);
            return true;
        }
        if complete_listings(&self.veto.free_text()) >= MIN_LISTINGS {
            self.end = End::Lines;
            return true;
        }
        if self.done_at.is_none() && new_task_done(&r.rec.lines, self.said_ms) {
            self.done_at = Some(Instant::now());
        }
        if r.status().ended {
            self.end = End::Ended;
            return true;
        }
        if self.done_at.is_some_and(|t| t.elapsed() >= AFTER_DONE) {
            self.end = End::TaskDone;
            return true;
        }
        false
    }
}

/// The run: see the module docs. `dir` is the run's temporary directory.
pub fn run(dir: &Path) -> Outcome {
    let _ = logs();
    portos_windows_desktop::make_dpi_aware();
    assert!(notepad_windows().is_empty(), "close every Notepad window first: the test opens its own and ends only that one");
    let browser = marketplace_window();
    let notepad = Notepad::open_file(dir, NOTEPAD_FILE);
    confirm_start();
    focus(browser, BROWSER);
    assert_on_primary(browser, BROWSER);
    still_marketplace(browser);
    let main = notepad.window;
    let veto = veto::install(Rules::new(SEARCH_TERM, TERM_USES), move || portos_windows_desktop::foreground() == Some(main));
    let mut rig = Rig::start(Some(notepad.pid), false);
    rig.strict_notepad(main);
    let said_ms = rig.ms(rig.say(PROMPT));
    let mut watch = Watch { veto, browser, watcher: Watcher::default(), seen: 0, said_ms, trip: None, end: End::Cap, done_at: None };
    let reached = rig.pump_until(CAP, |r| watch.step(r));
    let ended_ms = rig.ms(Instant::now());
    let f = rig.finish();
    let typed = watch.veto.free_text();
    let saved = notepad.save(!typed.trim().is_empty());
    drop(notepad);
    let end = if reached { watch.end } else { End::Cap };
    let scored = score(saved.as_deref().unwrap_or(&typed));
    let out = summary(&f, &watch, end, &scored, saved.is_some(), (said_ms, ended_ms));
    let listed = listing_lines(&scored);
    record(&f, &format!("{out}\n{listed}"), said_ms);
    println!("{out}\n{listed}");
    let owner_agrees = !scored.listings.is_empty()
        && ask("[market] Do these lines match the listings the page showed? Type y and Enter for yes, anything else for no.")
            .is_some_and(|a| a.eq_ignore_ascii_case("y") || a.eq_ignore_ascii_case("yes"));
    println!("[market] owner: the lines match the page {owner_agrees}");
    Outcome {
        end,
        trip: watch.trip,
        score: scored,
        saved: saved.is_some(),
        owner_agrees,
        stuck: f.stuck,
        left_held: f.left_held,
        dropped: f.dropped,
    }
}

/// Milliseconds from `from`, or `none`.
fn after(from: f64, t: Option<f64>) -> String {
    t.map_or_else(|| "none".into(), |t| format!("{:.0} ms", t - from))
}

/// The printed block (counts, timings, the command mix, the guard): no listing text.
fn summary(f: &Finished, w: &Watch, end: End, s: &Score, saved: bool, (said_ms, ended_ms): (f64, f64)) -> String {
    let d = timing::derived(&f.trace);
    let mut statuses = BTreeMap::<String, usize>::new();
    for s in result_statuses(&f.trace) {
        *statuses.entry(s).or_insert(0) += 1;
    }
    let guard = w.trip.as_ref().map_or_else(|| "no trip".to_owned(), |t| format!("TRIPPED on {t}"));
    let rejected: Vec<String> = s.rejected.iter().map(|(n, why)| format!("line {n}: {why}")).collect();
    [
        format!(
            "[market] end {end:?} after {:.0} s (close {:?}); guard: {guard}, commands judged {}",
            (ended_ms - said_ms) / 1_000.0,
            f.report.close_reason,
            w.watcher.guard.checked
        ),
        format!("[market] command mix {:?}; results {statuses:?}", command_mix(&f.trace)),
        format!(
            "[market] request to first command {}, to first Notepad typing {}; command->result median {} ms over {}, ack max {} ms over {}",
            after(said_ms, first_command_ms(&f.trace, said_ms)),
            after(said_ms, first_notepad_ms(&f.trace, &f.samples)),
            d["command_result_latency_ms_median"],
            d["command_result_count"],
            d["ack_latency_ms_max"],
            d["ack_count"]
        ),
        format!(
            "[market] Notepad lines typed: by the sink's record {}, by the trace {}",
            complete_lines(&w.veto.free_text()),
            complete_lines(&notepad_text(&f.trace, &f.samples))
        ),
        format!(
            "[market] Notepad saved {saved}; lines {}, listings {} (need {MIN_LISTINGS}), duplicates {}, rejected {rejected:?}",
            s.lines,
            s.listings.len(),
            s.duplicates
        ),
        format!("[market] keys left down {}, held file left {}, tap dropped {}", f.stuck, f.left_held, f.dropped),
    ]
    .join("\n")
}

/// The parsed lines, as the owner asked for them.
fn listing_lines(s: &Score) -> String {
    s.listings.iter().enumerate().map(|(i, l)| format!("[market] listing {}: {}", i + 1, l.line())).collect::<Vec<_>>().join("\n")
}

/// Scans what is printed (the listing lines included) and the trace for secrets, then writes the
/// trace and the metrics under the target's temporary directory.
fn record(f: &Finished, out: &str, said_ms: f64) {
    let jsonl = f.jsonl();
    scan(&f.report, &format!("{out}\n{jsonl}"));
    let metrics = json!({
        "derived": timing::derived(&f.trace),
        "command_mix": command_mix(&f.trace),
        "first_command_ms": first_command_ms(&f.trace, said_ms).map(|t| t - said_ms),
        "first_notepad_ms": first_notepad_ms(&f.trace, &f.samples).map(|t| t - said_ms),
    });
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("marketplace-{}", std::process::id()));
    let written = std::fs::create_dir_all(&dir)
        .and_then(|()| std::fs::write(dir.join("client-trace.jsonl"), &jsonl))
        .and_then(|()| std::fs::write(dir.join("metrics.json"), metrics.to_string()));
    println!("[market] trace written: {}", written.is_ok());
}
