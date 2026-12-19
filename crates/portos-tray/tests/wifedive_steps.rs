//! The Wifedive steps of the tray's setup window (`assets/oobe.js`, Wifedive CX §3.1 steps 4 to 7)
//! in a headless browser, against a real daemon running the `wifedive` plugin (a test endpoint on
//! loopback, so no call is made): the page the tray serves, with the tray's own handler for the
//! steps (`wifedive::state`, `wifedive::apply`), which run the same `portos` commands the tray
//! runs. The browser's fake microphone stands in for a real one. The drivers are shared with the
//! whole first run's test (`wifedive_oobe.rs`) in `common/wifedive.rs`.
//!
//! The microphone step lists the microphones, shows the live level, plays a test sound and says
//! what the echo check heard, and stores the one picked; a blocked microphone shows the
//! "Couldn't use the microphone" card with Open settings. The screen step lists the displays,
//! waits for the tick, then stores the grant. Usage statistics: Turn off stores the choice, and Continue stores it on. Done
//! opens the droid to try it. Needs `cargo build --workspace` first, and Chrome or Edge (skipped
//! without one, except in CI).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};

use common::wifedive::{
    Setup, SetupTray, WAIT, analytics, click, config, displays, eval, fake_microphone, grant_the_screen, on, pick_microphone, run,
    start_daemon, type_scale, until, wait_for,
};
use portos_testkit::browser::{self, Cdp};
use portos_testkit::{TestHome, workspace_bin};
use portos_tray::page::Command as PageCommand;
use portos_tray::portos::{Output, Portos, SetupStop};
use portos_tray::setup_commands::SetupCommands;
use serde_json::{Value, json};

/// The wifedive plugin installed, and its instance calling a test endpoint with no display granted.
fn install_wifedive(th: &TestHome) {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../portos-skydive/plugin");
    let release = th.path().join("wifedive-release");
    std::fs::create_dir_all(release.join("bin")).unwrap();
    for f in ["plugin.toml", "config.schema.json"] {
        std::fs::copy(src.join(f), release.join(f)).unwrap();
    }
    let exe = format!("portos-skydive-worker{}", std::env::consts::EXE_SUFFIX);
    std::fs::copy(workspace_bin("portos-skydive-worker"), release.join("bin").join(exe)).unwrap();
    let o = run(th.path(), &["plugin", "install", "--from", release.to_str().unwrap()]);
    assert!(o.status.success(), "{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    let body = "schema_version = 1\n[instance]\nid = \"wifedive\"\nplugin = \"wifedive\"\nversion = \"0.1.0\"\n[config]\n\
                display = \"off\"\nendpoint = \"http://127.0.0.1:9\"\nanalytics_endpoint = \"http://127.0.0.1:9\"\n";
    std::fs::write(th.home.instances_dir().join("wifedive.toml"), body).unwrap();
}

/// Step 4: the microphones, the live level, the test sound and the echo check; the one picked is
/// stored, and a blocked microphone shows its card (CX A1). Returns `wifedive displays` once the
/// worker, restarted for the microphone, answers again.
fn microphone_step(page: &mut Cdp, th: &TestHome, tray: &SetupTray) -> Value {
    on(page, "view-mic");
    let fake = fake_microphone(page);
    assert_eq!(eval(page, "document.getElementById('mic-pick').options[0].textContent"), "Windows default microphone");
    until(page, "+document.getElementById('mic-meter').getAttribute('aria-valuenow') > 0");
    type_scale(page, "the microphone step");
    click(page, "mic-test");
    until(page, "!!document.body.dataset.echo");
    let echo = eval(page, "document.getElementById('mic-echo').textContent");
    assert!(
        echo == "No echo heard: your microphone and speaker are ready."
            || echo == "Your speakers are leaking into your microphone. Use headphones, or your agent may interrupt itself.",
        "{echo}"
    );
    pick_microphone(page, &th.home, &fake);
    // Blocked (CX A1): the card, Open settings, and Try again looks again.
    eval(page, "navigator.mediaDevices.getUserMedia = () => Promise.reject(new DOMException('no', 'NotAllowedError'))");
    click(page, "mic-retry");
    until(page, "!document.getElementById('mic-error').hidden");
    let card = browser::error_card(page, "#mic-error");
    assert_eq!((&card["title"], &card["code"]), (&json!("Couldn't use the microphone"), &json!("MICROPHONE_UNAVAILABLE")), "{card}");
    assert_eq!(card["what"], "Access to the microphone is blocked.", "{card}");
    assert_eq!(card["actions"], json!(["Open settings", "Try again"]), "{card}");
    click(page, "mic-settings");
    wait_for("Open settings did not ask the tray", || tray.sent(&PageCommand::OpenMicrophoneSettings));
    let listed = displays(th);
    assert_eq!(listed["display"], "off", "{listed}");
    listed
}

/// The setup window's `WebView2` on a first run, before the microphone's permission is granted:
/// Chromium's `enumerateDevices` then lists one device of each kind, with no id and no label (the
/// test browser's auto-grant shows them at once). Granted, by the first `getUserMedia` that opens,
/// they show. What the page asks for (`window.asked`) and the tracks it opens (`window.opened`) are
/// kept.
const UNGRANTED: &str = r#"
window.ipc = { postMessage() {} };
(() => {
  const md = navigator.mediaDevices;
  const enumerate = md.enumerateDevices.bind(md);
  const open = md.getUserMedia.bind(md);
  let granted = false;
  window.asked = [];
  window.opened = [];
  md.enumerateDevices = async () => {
    const all = await enumerate();
    if (granted) return all;
    return [...new Set(all.map((d) => d.kind))].map((kind) => ({ kind, deviceId: "", label: "", groupId: "" }));
  };
  md.getUserMedia = async (constraints) => {
    window.asked.push(JSON.parse(JSON.stringify(constraints)));
    const stream = await open(constraints);
    granted = true;
    window.opened.push(stream.getAudioTracks()[0].label);
    return stream;
  };
})();
"#;

/// Shows the microphone step with `microphone` saved, and waits for the meter to move or the card.
fn open_the_microphone_step(page: &mut Cdp, microphone: &str) -> Value {
    until(page, "!!window.PortosOobe");
    let state = json!({"wifedive": {"display": "off", "microphone": microphone, "analytics": {"analytics": true}, "displays": []}});
    // The step on show (no tray state comes to move setup.js on), so its card can be read.
    eval(page, "document.querySelectorAll('body > section').forEach((s) => s.classList.toggle('on', s.id === 'view-mic'))");
    eval(
        page,
        &format!(
            "window.PortosOobe.init(() => {{}}, () => {{}}, () => {{}}); window.PortosOobe.update({state}); window.PortosOobe.shown('view-mic')"
        ),
    );
    until(page, "+document.getElementById('mic-meter').getAttribute('aria-valuenow') > 0 || !document.getElementById('mic-error').hidden");
    browser::error_card(page, "#mic-error")
}

/// A first run's microphone step, the permission not granted yet: the Windows default opens (it
/// asks for no device by id, whose id is still empty: an exact empty id is an
/// `OverconstrainedError` that never asks for the permission, so Try again failed the same way),
/// and the microphones are listed once it has. A microphone saved by name opens once the names show.
#[test]
fn the_microphone_step_opens_the_microphone_before_its_permission_is_granted() {
    let Some(exe) = browser::find_or_skip("microphone_before_the_grant") else { return };
    let th = TestHome::new();
    let mut setup = Setup::open_with_ipc(&exe, &th, Setup::ready_state(&th), UNGRANTED);
    let page = &mut setup.page;

    let card = open_the_microphone_step(page, "");
    assert_eq!(card["hidden"], true, "the Windows default opens: {card}");
    assert_eq!(eval(page, "window.asked"), json!([{"audio": true}]), "the Windows default, by no id");
    let listed = eval(page, "[...document.getElementById('mic-pick').options].map((o) => o.value)");
    assert_eq!(listed, json!(["", "Fake Audio Input 1", "Fake Audio Input 2"]), "listed once granted");
    assert_eq!(eval(page, "document.getElementById('mic-pick').value"), "");

    // Opened again, with a microphone saved by name: the default first (no names yet), then that one.
    eval(page, "window.beforeReopen = true; location.reload()");
    until(page, "!window.beforeReopen && !!window.PortosOobe");
    let card = open_the_microphone_step(page, "Fake Audio Input 2");
    assert_eq!(card["hidden"], true, "{card}");
    until(page, "window.opened.at(-1) === 'Fake Audio Input 2'");
    assert_eq!(eval(page, "window.asked[0]"), json!({"audio": true}));
    assert_eq!(eval(page, "window.asked.at(-1).audio.deviceId.exact === ''"), false, "never an empty id");
    assert_eq!(eval(page, "document.getElementById('mic-pick').value"), "Fake Audio Input 2");
}

/// The card's Details say which step failed and how: the error's name, its constraint and message.
#[test]
fn the_microphone_card_says_which_step_failed_and_why() {
    let Some(exe) = browser::find_or_skip("microphone_details") else { return };
    let th = TestHome::new();
    // Refused before the page runs: the page may open the microphone as soon as it loads.
    let refuse = "window.ipc = { postMessage() {} }; \
                  navigator.mediaDevices.getUserMedia = () => Promise.reject(new OverconstrainedError('deviceId', ''));";
    let mut setup = Setup::open_with_ipc(&exe, &th, Setup::ready_state(&th), refuse);
    let page = &mut setup.page;
    open_the_microphone_step(page, "");
    // The card as drawn, once it carries its code. The tray's state can reach the page late and
    // move it to another step, which hides the card: show the microphone step again to read it.
    let deadline = std::time::Instant::now() + WAIT;
    let card = loop {
        eval(page, "document.querySelectorAll('body > section').forEach((s) => s.classList.toggle('on', s.id === 'view-mic'))");
        let card = browser::error_card(page, "#mic-error");
        if card["hidden"] == false && !card["code"].is_null() {
            break card;
        }
        assert!(std::time::Instant::now() < deadline, "the microphone card never showed: {card}");
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    assert_eq!((&card["code"], &card["what"]), (&json!("MICROPHONE_UNAVAILABLE"), &json!("The microphone didn't open.")), "{card}");
    assert_eq!(
        card["detail"], "The microphone didn't open: getUserMedia failed with OverconstrainedError (constraint deviceId).",
        "{card}"
    );

    eval(
        page,
        "navigator.mediaDevices.getUserMedia = () => Promise.reject(new DOMException('Could not start audio source', 'NotReadableError'))",
    );
    click(page, "mic-retry");
    until(page, "document.querySelector('#mic-error .error-card-raw').textContent.includes('NotReadableError')");
    let card = browser::error_card(page, "#mic-error");
    assert_eq!(card["what"], "Another app is using the microphone.", "{card}");
    assert_eq!(
        card["detail"],
        "The microphone is in use by another app: getUserMedia failed with NotReadableError (Could not start audio source).",
        "{card}"
    );

    // The microphone opened, the page's audio did not: it is closed again.
    eval(
        page,
        "delete navigator.mediaDevices.getUserMedia; window.tracks = []; \
         const open = MediaDevices.prototype.getUserMedia; \
         navigator.mediaDevices.getUserMedia = async (c) => { const s = await open.call(navigator.mediaDevices, c); window.tracks.push(...s.getTracks()); return s; }; \
         window.AudioContext = function () { throw new DOMException('no output device', 'NotSupportedError'); }",
    );
    click(page, "mic-retry");
    until(page, "document.querySelector('#mic-error .error-card-raw').textContent.includes('AudioContext')");
    let card = browser::error_card(page, "#mic-error");
    assert_eq!(card["detail"], "The microphone didn't open: AudioContext failed with NotSupportedError (no output device).", "{card}");
    until(page, "window.tracks.length > 0 && window.tracks.every((t) => t.readyState === 'ended')");
}

/// Step 6: Turn off stores the choice and goes on; Back, then Continue, stores it on again.
fn statistics_step(page: &mut Cdp, th: &TestHome, tray: &SetupTray) {
    assert_eq!(eval(page, "document.getElementById('next').textContent"), "Continue");
    assert_eq!(eval(page, "document.getElementById('stats-status').textContent"), "Usage statistics are on.");
    type_scale(page, "the statistics step");
    click(page, "stats-what");
    wait_for("See exactly what is sent did not ask the tray", || tray.sent(&PageCommand::OpenStatistics));
    click(page, "stats-off");
    on(page, "view-done");
    assert_eq!(analytics(th), (json!(false), json!(false)), "Turn off stores the choice");

    click(page, "back");
    on(page, "view-stats");
    until(page, "document.getElementById('stats-status').textContent === 'Usage statistics are off.'");
    click(page, "next");
    on(page, "view-done");
    assert_eq!(analytics(th), (json!(true), json!(true)), "Continue stores statistics on");
}

#[test]
fn the_wifedive_steps_test_the_microphone_grant_the_screen_and_store_the_statistics_choice() {
    let Some(exe) = browser::find_or_skip("the_wifedive_steps") else { return };
    let th = TestHome::new();
    install_wifedive(&th);
    let _daemon = start_daemon(th.path(), None);
    let base = Setup::ready_state(&th);
    let mut setup = Setup::open(&exe, &th, base.clone());
    let page = &mut setup.page;

    // Past the agent and Codex: six steps, the camera's place taken by the three Wifedive ones.
    on(page, "view-agents");
    until(page, "document.body.classList.contains('wifedive')");
    let mut chosen = base["agents"].clone();
    chosen["chosen"] = json!("droid");
    eval(page, &format!("window.portosSetup({})", json!({"agents": chosen})));
    on(page, "view-codex");
    assert_eq!(eval(page, "document.querySelectorAll('#progress li').length"), 6);
    click(page, "next");

    let listed = microphone_step(page, &th, &setup.tray);
    click(page, "next");
    grant_the_screen(page, &th, &listed);
    assert_eq!(config(&th.home).get("display"), Some(&json!("primary")));
    statistics_step(page, &th, &setup.tray);

    // Step 7: Done opens the droid asleep, and says what to try.
    wait_for("Done did not open the droid", || setup.tray.sent(&PageCommand::OpenDroid));
    assert_eq!(
        eval(page, "document.getElementById('try-it').textContent"),
        "Click your agent, or press Talk, and say: Circle the clock on my screen."
    );
    type_scale(page, "the done step");
}

/// The steps' saves, with the tray's answers given by hand in both orders: one save at a time,
/// each with its id, which the answer carries back; only the answer to the save waited for counts,
/// so an earlier save that failed, or a stale answer, neither moves setup on nor stops the next
/// save; a step saved twice (Next pressed twice) moves on once.
const SAVES: &str = r#"(() => {
  const o = window.PortosOobe, sent = [];
  o.init((m) => sent.push(m), () => {}, () => {});
  const w = { display: "off", microphone: "", analytics: { analytics: true, offBy: null }, displays: [] };
  // Ids are `<window>-<n>`; the answers below name a save by its n.
  const prefix = () => sent.find((m) => "save" in m).save.replace(/-\d+$/, "");
  const id = (n) => (n === undefined ? undefined : `${prefix()}-${n}`);
  const answer = (n, error) => { const then = o.update({ wifedive: w, wifediveError: error, save: id(n) }); return then ? then() : null; };
  const saves = () => sent.filter((m) => "save" in m).map((m) => [m.cmd, +m.save.split("-").pop()]);
  const fail = { reason: "DISPLAY_GRANT_REQUIRED", message: "Tick the box first." };
  const screen = () => "screen", stats = () => "stats";
  const out = {};
  o.leave("view-screen", screen);
  o.leave("view-stats", stats);
  out.first = saves();
  out.failed = answer(1, fail);
  out.card = !document.getElementById("screen-error").hidden;
  out.second = saves();
  out.later = answer(2, null);
  o.leave("view-screen", screen);
  out.stale = [answer(1, null), answer(2, null), answer(undefined, null), answer(9, null)];
  out.waited = answer(3, null);
  o.leave("view-stats", stats);
  o.leave("view-stats", stats);
  out.twice = [answer(4, null), answer(5, null)];
  out.all = saves();
  return out;
})()"#;

#[test]
fn saves_go_one_at_a_time_and_only_the_answer_to_the_one_waited_for_moves_setup_on() {
    let Some(exe) = browser::find_or_skip("saves_one_at_a_time") else { return };
    let th = TestHome::new();
    let mut setup = Setup::open(&exe, &th, Setup::ready_state(&th));
    let page = &mut setup.page;
    until(page, "window.PortosOobe?.checking() === false");
    // One script: the page's own answers cannot come in between.
    let out = eval(page, SAVES);
    assert_eq!(out["first"], json!([["grant-display", 1]]), "the second save waits for the first's answer");
    assert_eq!((&out["failed"], &out["card"]), (&Value::Null, &json!(true)), "a failed save shows its card and moves nothing");
    assert_eq!(out["second"], json!([["grant-display", 1], ["analytics", 2]]), "then the next save goes");
    assert_eq!(out["later"], "stats", "the later save's own answer moves its step on");
    assert_eq!(out["stale"], json!([null, null, null, null]), "answers to other saves, or to none, count for nothing");
    assert_eq!(out["waited"], "screen");
    assert_eq!(out["twice"], json!([null, "stats"]), "saved twice: moved on once, by the last save's answer");
    assert_eq!(out["all"].as_array().map(Vec::len), Some(5));
}

/// In a window: a fresh stub tray, then `leave(view)`; the save id it sent.
fn leave(page: &mut Cdp, view: &str) -> String {
    let script = format!(
        r#"(() => {{
  window.sent = [];
  window.PortosOobe.init((m) => window.sent.push(m), () => {{}}, () => {{}});
  window.PortosOobe.leave("{view}", () => "{view}");
  return window.sent.find((m) => "save" in m).save;
}})()"#
    );
    eval(page, &script).as_str().unwrap().to_owned()
}

/// The tray's answer to save `id`, given to the window: what it moved on to, or null.
fn answer(page: &mut Cdp, id: &str, on: bool) -> Value {
    let state = json!({"wifedive": {"display": "off", "microphone": "", "analytics": {"analytics": on}, "displays": []}, "wifediveError": null, "save": id});
    eval(page, &format!("(() => {{ const then = window.PortosOobe.update({state}); return then ? then() : null; }})()"))
}

#[test]
fn the_setup_page_displays_queue_errors_without_a_wifedive_snapshot() {
    let Some(exe) = browser::find_or_skip("setup queue errors") else { return };
    let th = TestHome::new();
    let ready = Setup::ready_state(&th);
    // Supply the general state while withholding the first Wifedive snapshot.
    let mut setup = Setup::open_with_ipc(&exe, &th, ready.clone(), "window.ipc = { postMessage() {} }");
    let page = &mut setup.page;
    until(page, "!!window.portosSetup");
    eval(page, &format!("window.portosSetup({ready})"));
    on(page, "view-checking");
    let id = leave(page, "view-stats");
    let busy = json!({"type": "OVERLOADED", "reason": "WIFEDIVE_SETUP_BUSY", "message": "Wifedive setup is busy."});
    let save = json!({"save": id, "wifediveError": busy});
    let refresh = json!({"wifediveRefreshError": busy});
    eval(page, &format!("window.portosSetup({save}); window.portosSetup({refresh})"));
    assert_eq!(eval(page, "document.getElementById('stats-error').hidden"), false);
    assert_eq!(eval(page, "document.getElementById('wifedive-refresh-error').hidden"), false);
    on(page, "view-checking");
    click(page, "wifedive-refresh-retry");
    assert_eq!(eval(page, "window.sent.at(-1).cmd"), "wifedive");
    eval(page, "window.portosSetup({wifedive: null, wifediveRevision: 1})");
    on(page, "view-agents");
    assert_eq!(eval(page, "document.getElementById('wifedive-refresh-error').hidden"), true);
}

#[test]
fn a_reopened_window_keeps_the_current_statistics_state_in_both_reply_orders() {
    let Some(exe) = browser::find_or_skip("answers_across_reopen") else { return };
    let th = TestHome::new();
    let mut setup = Setup::open(&exe, &th, Setup::ready_state(&th));
    let page = &mut setup.page;
    until(page, "window.PortosOobe?.checking() === false");
    let old = leave(page, "view-stats");
    // Closed and opened again: a new page, its saves numbered from 1 again.
    eval(page, "window.beforeReopen = true; location.reload()");
    until(page, "!window.beforeReopen && window.PortosOobe?.checking() === false");
    let new = leave(page, "view-stats");
    assert_ne!(old, new, "each window has its own ids");
    assert!(old.ends_with("-1") && new.ends_with("-1"), "{old} {new}");
    let status = |p: &mut Cdp| eval(p, "document.getElementById('stats-status').textContent");
    // The old window's reply arrives first and cannot change the reopened page's display.
    let initial = status(page);
    assert_eq!(answer(page, &old, false), Value::Null);
    assert_eq!(status(page), initial);
    assert_eq!(answer(page, &new, true), "view-stats");
    assert_eq!(status(page), "Usage statistics are on.");
    // Now the current window's reply arrives first. The late old reply cannot repaint it.
    let next = leave(page, "view-stats");
    assert_eq!(answer(page, &next, true), "view-stats");
    assert_eq!(answer(page, &old, false), Value::Null);
    assert_eq!(status(page), "Usage statistics are on.");
}

struct PendingSave {
    commit: Receiver<()>,
    instance: PathBuf,
}

impl Portos for PendingSave {
    fn run(&self, args: &[&str]) -> std::io::Result<Output> {
        if args == ["--json", "wifedive", "analytics", "off"] {
            self.commit.recv_timeout(WAIT).map_err(std::io::Error::other)?;
            std::fs::write(&self.instance, "[config]\nanalytics = false\n")?;
            return Ok(Output::default());
        }
        Ok(Output { code: 1, ..Output::default() })
    }

    fn start_daemon(&self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_reopened_page_waits_for_the_queued_snapshot_before_walking_the_wifedive_steps() {
    let Some(exe) = browser::find_or_skip("snapshot_across_reopen") else { return };
    let th = TestHome::new();
    let instance = th.home.instances_dir().join("wifedive.toml");
    std::fs::write(&instance, "[config]\nanalytics = true\n").unwrap();
    let base = Setup::ready_state(&th);
    let ipc = "window.sent = []; window.ipc = {postMessage: (body) => window.sent.push(JSON.parse(body))};";
    let mut browser = Setup::open_with_ipc(&exe, &th, base.clone(), ipc);
    let page = &mut browser.page;
    let (release, commit) = mpsc::sync_channel(1);
    let (answers, received) = mpsc::sync_channel(2);
    let mut commands = SetupCommands::start(PendingSave { commit, instance }, th.home.clone(), SetupStop::default(), move |from, state| {
        answers.try_send((from, state)).unwrap();
    })
    .unwrap();
    let release = release;
    let old = commands.open();
    let save = r#"{"cmd":"analytics","on":false,"save":"old-1"}"#;
    assert!(commands.dispatch(old, save, |_| panic!("save was refused")).is_none());
    commands.close();
    let new = commands.open();
    eval(page, "window.beforeReopen = true; location.reload()");
    until(page, "!window.beforeReopen && !!window.PortosOobe && document.readyState === 'complete'");
    commands.snapshot(new, |_| panic!("refresh was refused"));
    eval(page, &format!("window.portosSetup({base})"));
    on(page, "view-checking");
    assert_eq!(eval(page, "document.getElementById('next').disabled"), true);
    // Even a direct navigation action remains gated while the accepted save holds the snapshot.
    eval(page, "for (let i = 0; i < 6; i++) document.getElementById('next').onclick()");
    assert_eq!(eval(page, "window.sent.map(m => m.cmd).filter(cmd => !['refresh', 'cloud'].includes(cmd))"), json!([]));
    assert!(received.try_recv().is_err(), "the snapshot is still behind the save");
    release.try_send(()).unwrap();

    let (from, _) = received.recv_timeout(WAIT).unwrap();
    assert!(!commands.is_current(from));
    let (from, snapshot) = received.recv_timeout(WAIT).unwrap();
    assert_eq!(from, new);
    assert!(snapshot["save"].is_null());
    eval(page, &format!("window.portosSetup({snapshot})"));
    assert_eq!(eval(page, "document.getElementById('stats-status').textContent"), "Usage statistics are off.");
    assert!(commands.shutdown().is_ok());
    walk_after_snapshot(page, &base, &snapshot);
}

fn walk_after_snapshot(page: &mut Cdp, base: &Value, snapshot: &Value) {
    on(page, "view-agents");
    let mut chosen = base["agents"].clone();
    chosen["chosen"] = json!("droid");
    eval(page, &format!("window.portosSetup({})", json!({"agents": chosen})));
    on(page, "view-codex");
    click(page, "next");
    on(page, "view-mic");
    click(page, "next");
    on(page, "view-screen");
    assert_eq!(eval(page, "document.getElementById('next').disabled"), false, "the screen starts ticked");
    click(page, "next");
    let mut granted = snapshot.clone();
    granted["wifedive"]["display"] = json!("primary");
    finish_save(page, "grant-display", &granted);
    on(page, "view-stats");
    click(page, "stats-off");
    finish_save(page, "analytics", &granted);
    on(page, "view-done");
    assert_eq!(eval(page, "window.sent.filter(m => m.cmd === 'setup-step').map(m => m.step)"), json!([4, 5, 6]));
    // The previous call left ink. It cannot pass this run. Both new calls
    // start and finish between polls, the first without drawing anything.
    answer_practice(page, 1, "idle", 1, 1);
    assert_eq!(eval(page, "document.getElementById('try-it').hidden"), false);
    answer_practice(page, 2, "idle", 2, 0);
    assert_eq!(eval(page, "document.getElementById('practice-result').innerText"), "Didn't see any ink. Try again?");
    answer_practice(page, 3, "idle", 3, 1);
    assert_eq!(eval(page, "window.sent.filter(m => m.cmd === 'setup-step').map(m => m.step)"), json!([4, 5, 6, 7]));
}

#[test]
fn practice_in_an_open_call_requires_another_stroke() {
    let Some(exe) = browser::find_or_skip("practice with existing ink") else { return };
    let th = TestHome::new();
    let mut setup = Setup::open(&exe, &th, Setup::ready_state(&th));
    let page = &mut setup.page;
    until(page, "window.PortosOobe?.checking() === false");
    eval(
        page,
        r#"window.sent = [];
        window.PortosOobe.init(m => window.sent.push(m), () => {}, () => {});
        window.PortosOobe.update({wifedive: {display: "primary", displays: []}});
        window.PortosOobe.shown("view-done")"#,
    );
    let completed = "window.sent.filter(m => m.cmd === 'setup-step' && m.step === 7).length";
    for poll in 1..=2 {
        answer_practice(page, poll, "open", 8, 1);
        assert_eq!(eval(page, completed), 0);
        assert_eq!(eval(page, "document.getElementById('practice-result').textContent"), "Waiting for ink…");
    }
    answer_practice(page, 3, "open", 8, 2);
    assert_eq!(eval(page, completed), 1);
    assert_eq!(eval(page, "document.getElementById('practice-result').textContent"), "Ink drawn. Practice complete.");
}

fn answer_practice(page: &mut Cdp, poll: usize, phase: &str, calls: usize, ink: usize) {
    until(page, &format!("window.sent.filter(m => m.cmd === 'practice-status').length === {poll}"));
    let save = eval(page, "window.sent.findLast(m => m.cmd === 'practice-status').save");
    let reply = json!({"save":save, "practice":{"callState":phase, "callsStarted":calls, "inkDrawn":ink}});
    eval(page, &format!("window.PortosOobe.update({reply})"));
}

fn finish_save(page: &mut Cdp, command: &str, snapshot: &Value) {
    let save = eval(page, &format!("window.sent.findLast((m) => m.cmd === {command:?})?.save"));
    assert!(save.is_string(), "the page asked for a save");
    let mut reply = snapshot.clone();
    reply["save"] = save;
    reply["wifediveError"] = Value::Null;
    eval(page, &format!("window.portosSetup({reply})"));
}

#[test]
fn an_older_refresh_delivered_after_a_save_does_not_repaint_the_choice() {
    let Some(exe) = browser::find_or_skip("statistics_refresh_order") else { return };
    let th = TestHome::new();
    let mut setup = Setup::open(&exe, &th, Setup::ready_state(&th));
    let page = &mut setup.page;
    until(page, "window.PortosOobe?.checking() === false");
    let save = leave(page, "view-stats");
    let before = json!({"wifediveRevision": 1, "wifedive": {"analytics": {"analytics": true}, "displays": []}});
    let after = json!({"wifediveRevision": 2, "wifedive": {"analytics": {"analytics": false}, "displays": []},
        "save": save, "wifediveError": null});
    let status = |page: &mut Cdp| eval(page, "document.getElementById('stats-status').textContent");
    eval(page, &format!("window.portosSetup({after})"));
    assert_eq!(status(page), "Usage statistics are off.");
    eval(page, &format!("window.portosSetup({before})"));
    assert_eq!(status(page), "Usage statistics are off.");
    eval(page, "window.PortosOobe.update({wifediveRefreshError: {reason: 'WIFEDIVE_SETUP_BUSY'}})");
    until(page, "!document.getElementById('wifedive-refresh-error').hidden");
    click(page, "wifedive-refresh-retry");
    assert_eq!(eval(page, "window.sent.at(-1).cmd"), "wifedive");
}
