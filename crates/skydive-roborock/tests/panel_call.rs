//! The panel as a Skydive host, against the simulated robot over loopback WebRTC: a fake model
//! server clicks the Forward button and the robot moves; a sound reaches the robot's speaker; the
//! model's typed move line drives the robot, Esc stops it and Go home docks it; the macro row and
//! the writer make, play, find, pin and delete macros; the model hears the sounds we play through
//! the mixer; `--view` sees the pictures the call encodes.

use std::sync::Arc;
use std::time::{Duration, Instant};

use portos_testkit::skydive::{FakeSkydive, Script, Step};
use serde_json::json;
use skydive::{Button, Config, Credentials, InputSink, Key, Size};
use skydive_roborock::app::{App, MacroFiles, PanelInput, Parts};
use skydive_roborock::macros::{Filter, Kind};
use skydive_roborock::mixer::{self, HeardSpeaker, Mixer};
use skydive_roborock::panel::writer::piano_bars;
use skydive_roborock::panel::{Field, PanelState, Preview, WriterView, status_lines};
use skydive_roborock::rtc::SimRig;
use skydive_roborock::timeline::Timeline;
use skydive_roborock::view::View;
use skydive_roborock::{Bounds, Motion, Panel, PanelButton, Robot, Sound, World};

const DEADLINE: Duration = Duration::from_secs(30);
const PANEL: Size = Size::new(1024, 576);

fn until(what: &str, f: impl Fn() -> bool) {
    let deadline = Instant::now() + DEADLINE;
    while !f() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn rig_and_app() -> (SimRig, App, skydive::Surface, Arc<Timeline>) {
    rig_and_app_full(Bounds::default(), &MacroFiles::default(), |parts| parts)
}

fn rig_and_app_with(bounds: Bounds, files: &MacroFiles) -> (SimRig, App, skydive::Surface, Arc<Timeline>) {
    rig_and_app_full(bounds, files, |parts| parts)
}

/// [`rig_and_app_with`] with the robot's parts changed by `parts` first.
fn rig_and_app_full(
    bounds: Bounds,
    files: &MacroFiles,
    parts: impl FnOnce(Parts) -> Parts,
) -> (SimRig, App, skydive::Surface, Arc<Timeline>) {
    let rig = SimRig::start(World::demo(), bounds).unwrap_or_else(|e| unreachable!("rig: {e}"));
    until("the first camera picture over WebRTC", || rig.camera.frames_received() > 0);
    let timeline = Arc::new(Timeline::memory());
    let (surface, frames) = skydive::surface(PANEL);
    let app = App::start_with(parts(rig.parts()), frames, Panel::new(PANEL.width, PANEL.height), Arc::clone(&timeline), files)
        .unwrap_or_else(|e| unreachable!("app: {e}"));
    (rig, app, surface, timeline)
}

#[test]
fn the_model_clicks_forward_and_the_simulated_robot_moves() {
    let (rig, app, surface, timeline) = rig_and_app();
    let (x, y, w, h) = app.panel().button_rect(PanelButton::Move(Motion::Forward));
    let (cx, cy) = (x + w / 2, y + h / 2);
    let commands = json!({"type": "computer.commands", "event_id": "event_commands", "batch_seq": 1, "updates": [
        {"op": "ready", "command_id": "cmd_move", "command": {"type": "computer.move", "x": {"absolute": cx}, "y": {"absolute": cy}}},
        {"op": "ready", "command_id": "cmd_click", "command": {"type": "computer.click", "button": "left"}}]});
    let fake = FakeSkydive::start(Script {
        steps: vec![
            Step::SessionCreated,
            Step::AwaitClient { type_: "input.text.append".into(), timeout: DEADLINE },
            Step::SendFresh(commands),
            Step::AwaitClient { type_: "computer.command.results".into(), timeout: DEADLINE },
        ],
        accept_text: false,
    });
    let start_x = rig.sim.pose().x;
    let config = Config::builder()
        .surface(surface)
        .input(app.input())
        .instructions("Drive forward one step.")
        .credentials(Credentials::Fake)
        .endpoint(fake.endpoint())
        .loopback()
        .connect_timeout(DEADLINE)
        .build()
        .unwrap_or_else(|e| unreachable!("config: {e}"));
    let call = skydive::start(config).unwrap_or_else(|e| unreachable!("call: {e}"));

    let deadline = Instant::now() + DEADLINE;
    while app.controls().status().last_done != Some(1) {
        if Instant::now() > deadline {
            let types: Vec<String> = fake.received().iter().map(|m| m["type"].to_string()).collect();
            let results: Vec<String> =
                fake.received().iter().filter(|m| m["type"] == "computer.command.results").map(ToString::to_string).collect();
            panic!(
                "no move: script error {:?}, received {types:?}, results {results:?}, inputs {:?}, status {:?}",
                fake.script_error(),
                timeline.rows("input"),
                app.controls().status()
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let moved = rig.sim.pose().x - start_x;
    assert!((moved - 0.3).abs() < 0.03, "moved {moved} m");
    until("the move on camera", || !timeline.rows("visible").is_empty());
    until("the fake to see the results", || fake.script_finished());
    assert_eq!(fake.script_error(), None);

    let moves = timeline.rows("move");
    assert_eq!(moves.len(), 1, "{moves:?}");
    assert_eq!(moves[0]["ok"], true);
    assert_eq!(moves[0]["motion"], "Forward");
    let inputs = timeline.rows("input");
    assert!(inputs.iter().any(|r| r["by"] == "model" && r["what"] == "press Forward"), "{inputs:?}");
    assert!(app.painted() > 0);

    let report = call.end();
    assert!(report.frames_sent > 0);
    app.stop();
    assert_eq!(
        rig.sim.move_and_wait(9, skydive_roborock::step(Motion::Forward, &Bounds::default())).err().map(|e| e.to_string()),
        Some("remote control is not active".into())
    );
    rig.stop();
}

#[test]
fn a_sound_goes_over_the_camera_session_and_a_second_is_refused_while_it_plays() {
    let (rig, app, _surface, timeline) = rig_and_app();
    until("the camera session", || rig.camera.connected());
    app.click(PanelButton::Sound(Sound::Alarm));
    app.click(PanelButton::Sound(Sound::Happy));
    until("the robot to hear the sound", || rig.heard_samples() > 0);
    let sounds = timeline.rows("sound");
    assert_eq!(sounds.len(), 2, "{sounds:?}");
    assert_eq!(sounds[0]["ok"], true);
    assert_eq!(sounds[1]["ok"], false, "the second sound is refused while the first plays");
    app.stop();
    rig.stop();
}

/// Clicks the centre of `b` as the model would.
fn click(input: &mut PanelInput, app: &App, b: PanelButton) {
    let (x, y, w, h) = app.panel().button_rect(b);
    assert_eq!(input.pointer(x + w / 2, y + h / 2), Ok(()));
    assert_eq!(input.button(Button::Left, true), Ok(()));
    assert_eq!(input.button(Button::Left, false), Ok(()));
}

fn press_key(input: &mut PanelInput, key: Key) {
    assert_eq!(input.key(key, true), Ok(()));
    assert_eq!(input.key(key, false), Ok(()));
}

#[test]
fn the_model_types_a_move_line_stops_it_with_esc_and_sends_the_robot_home() {
    let (rig, app, _surface, timeline) = rig_and_app();
    let mut input = app.input();
    let start = rig.sim.pose();

    click(&mut input, &app, PanelButton::Field(Field::Move));
    assert_eq!(input.text("F0.6 L45"), Ok(()));
    press_key(&mut input, Key::ENTER);
    until("the line to finish", || {
        let s = app.controls().status();
        s.last_done == Some(2) && s.queued_ms == 0 && s.running.is_none() && !rig.sim.moving()
    });
    let pose = rig.sim.pose();
    let moved = (pose.x - start.x).hypot(pose.y - start.y);
    // The turn is sent 150 ms early and takes over the last 150 ms of the drive.
    assert!(moved > 0.54 && moved < 0.62, "moved {moved} m: {pose:?}");
    assert!(((pose.heading - start.heading).to_degrees() - 45.0).abs() < 3.0, "{pose:?}");
    assert_eq!(app.controls().status().last_error, None);
    let inputs = timeline.rows("input");
    assert!(inputs.iter().any(|r| r["what"] == "line F0.6 L45"), "{inputs:?}");

    // Esc stops the robot halfway through a line, even with the MOVE line focused.
    click(&mut input, &app, PanelButton::Field(Field::Move));
    assert_eq!(input.text("F1.5"), Ok(()));
    press_key(&mut input, Key::ENTER);
    let before = rig.sim.pose();
    until("the robot to drive", || rig.sim.pose().x.hypot(rig.sim.pose().y) > before.x.hypot(before.y) + 0.05);
    press_key(&mut input, Key::ESCAPE);
    until("the robot to stop", || !rig.sim.moving());
    let stopped = rig.sim.pose();
    assert!((stopped.x - before.x).hypot(stopped.y - before.y) < 1.0, "stopped well short of 1.5 m: {stopped:?}");
    assert_eq!(app.controls().status().queued_ms, 0);

    click(&mut input, &app, PanelButton::GoHome);
    assert!(app.controls().status().going_home);
    until("the robot to dock", || rig.sim.docked() == Ok(Some(true)));
    until("the panel to see it docked", || !app.controls().status().going_home);
    app.stop();
    rig.stop();
}

#[test]
fn a_bad_token_is_named_on_the_status_line_and_the_guide_is_short() {
    let (rig, app, _surface, _timeline) = rig_and_app();
    let mut input = app.input();
    click(&mut input, &app, PanelButton::Field(Field::Move));
    assert_eq!(input.text("X1 F0.3\n"), Ok(()), "a typed newline is Enter");
    until("the error", || app.controls().status().last_error.is_some());
    let state = PanelState { status: app.controls().status(), ..PanelState::default() };
    let lines = status_lines(&state);
    assert!(lines.iter().any(|l| l.contains(r#"token 1 "X1""#)), "{lines:?}");
    assert_eq!(app.controls().status().last_done, None, "nothing of the line was sent");
    assert_eq!(app.field_text(Field::Move), "X1 F0.3", "a refused line stays to be fixed");
    // Backspace edits the focused line; digits typed into it do not play sounds.
    press_key(&mut input, Key::BACKSPACE);
    assert_eq!(input.text("6"), Ok(()));
    assert_eq!(app.field_text(Field::Move), "X1 F0.6");

    let guide = app.guide();
    assert!(guide.len() < 600, "{} characters", guide.len());
    for needle in ["F0.6", "L45", "AL0.5", "M0.2,0,0.5", "W2", "STOP when unsure"] {
        assert!(guide.contains(needle), "the guide names {needle}");
    }
    app.stop();
    rig.stop();
}

/// The wiggle from the spec (3.4): 0.1 m out, a twist, 0.1 m back.
const WIGGLE: &str = "M0.2,0,0.5 M0,0.8,0.25 M0,-0.8,0.5 M0,0.8,0.25 M-0.2,0,0.5";

/// Port OS's limits: durations in steps of 50 ms (the wiggle's 0.25 s needs them).
fn port_os_bounds() -> Bounds {
    Bounds { duration_increment_ms: 50, ..Bounds::default() }
}

fn writer(app: &App) -> WriterView {
    app.state().writer.unwrap_or_else(|| unreachable!("the writer is open"))
}

/// The slot of macro `name` on the page shown.
fn slot(app: &App, name: &str) -> usize {
    let row = app.state().macros;
    row.buttons.iter().position(|b| b.name == name).unwrap_or_else(|| unreachable!("{name} is on the page: {row:?}"))
}

fn shown(app: &App) -> Vec<String> {
    app.state().macros.buttons.into_iter().map(|b| b.name).collect()
}

/// Clicks a text field and types into it.
fn type_into(input: &mut PanelInput, app: &App, f: Field, text: &str) {
    click(input, app, PanelButton::Field(f));
    assert_eq!(input.text(text), Ok(()));
}

/// New, the text, the name, Save: a macro of the session.
fn save_macro(input: &mut PanelInput, app: &App, kind: Kind, name: &str, text: &str) {
    click(input, app, PanelButton::MacroNew);
    click(input, app, PanelButton::Tab(kind));
    type_into(input, app, Field::Text, text);
    type_into(input, app, Field::Name, name);
    click(input, app, PanelButton::Save);
    assert!(app.state().writer.is_none(), "{name} saved: {:?}", app.state().writer);
}

/// Waits for the queue to empty and the robot to stand still, `n` moves done in all.
fn until_moves_done(app: &App, rig: &SimRig, timeline: &Timeline, n: usize) {
    until("the moves to finish", || {
        let s = app.controls().status();
        timeline.rows("move").len() >= n && s.queued_ms == 0 && s.running.is_none() && !rig.sim.moving()
    });
}

#[test]
fn new_type_preview_save_adds_a_button() {
    let (rig, app, _surface, timeline) = rig_and_app_with(port_os_bounds(), &MacroFiles::default());
    let mut input = app.input();
    click(&mut input, &app, PanelButton::MacroNew);
    let state = app.state();
    assert_eq!(state.writer.as_ref().map(|w| w.kind), Some(Kind::Moves));
    assert_eq!(state.focus, Some(Field::Text), "typing goes into the text box");
    assert!(!state.visible().contains(&PanelButton::Delete), "Delete is absent for a new draft");
    assert!(!state.visible().contains(&PanelButton::Go), "the writer takes the place of MOVE");
    assert_eq!(input.text(WIGGLE), Ok(()));
    press_key(&mut input, Key::ENTER);
    let w = writer(&app);
    assert_eq!(w.summary, "5 moves · 0.2 m · 2.0 s · ends at start");
    assert!(w.ok);
    assert!(matches!(&w.preview, Preview::Path(p) if p.len() > 10), "{:?}", w.preview);
    type_into(&mut input, &app, Field::Name, "wiggle");
    click(&mut input, &app, PanelButton::Save);
    assert!(app.state().writer.is_none(), "saved and closed");
    assert!(app.state().macros.buttons.iter().any(|b| b.name == "wiggle" && b.kind == Kind::Moves && !b.pinned));
    assert_eq!(app.book().get("wiggle").map(|m| m.text.clone()), Some(WIGGLE.to_owned()));

    // Its button plays it: out, twist, back to about the start. The simulator offers no
    // move-batch, so each move is sent 150 ms before the last one ends and takes over from it;
    // the shape is only rough (with batches it comes out true, spec 3.5).
    let start = rig.sim.pose();
    click(&mut input, &app, PanelButton::Macro(slot(&app, "wiggle")));
    until_moves_done(&app, &rig, &timeline, 5);
    let end = rig.sim.pose();
    assert!((end.x - start.x).hypot(end.y - start.y) < 0.06, "back near the start: {start:?} {end:?}");
    assert!((end.heading - start.heading).abs() < 0.25, "facing about the same way: {start:?} {end:?}");
    let moves = timeline.rows("move");
    assert_eq!(moves.len(), 5, "{moves:?}");
    assert!(moves.iter().all(|m| m["ok"] == true), "{moves:?}");
    assert_eq!(app.controls().status().last_error, None);
    app.stop();
    rig.stop();
}

#[test]
fn bad_token_named_in_the_summary() {
    let (rig, app, _surface, _timeline) = rig_and_app();
    let mut input = app.input();
    click(&mut input, &app, PanelButton::MacroNew);
    assert_eq!(input.text("F0.3 X1 L90\n"), Ok(()), "Enter is Preview");
    let w = writer(&app);
    assert!(w.summary.contains(r#"token 2 "X1""#), "{}", w.summary);
    assert!(!w.ok);
    assert_eq!(w.preview, Preview::Empty);
    type_into(&mut input, &app, Field::Name, "bad");
    click(&mut input, &app, PanelButton::Save);
    assert!(writer(&app).summary.contains(r#"token 2 "X1""#), "Save is refused with the same reason");
    assert!(app.book().get("bad").is_none());
    app.stop();
    rig.stop();
}

#[test]
fn save_over_an_existing_name_asks_first() {
    let (rig, app, _surface, _timeline) = rig_and_app();
    let mut input = app.input();
    save_macro(&mut input, &app, Kind::Moves, "sq", "F0.1");
    click(&mut input, &app, PanelButton::MacroNew);
    type_into(&mut input, &app, Field::Text, "F0.2");
    type_into(&mut input, &app, Field::Name, "sq");
    click(&mut input, &app, PanelButton::Save);
    assert!(writer(&app).summary.contains("replace sq?"), "{}", writer(&app).summary);
    assert_eq!(app.book().get("sq").map(|m| m.text.clone()), Some("F0.1".into()), "not replaced yet");
    // Anything in between (here a typed character) forgets the first click.
    assert_eq!(input.text(" "), Ok(()));
    click(&mut input, &app, PanelButton::Save);
    assert!(app.state().writer.is_some(), "asked again");
    click(&mut input, &app, PanelButton::Save);
    assert!(app.state().writer.is_none(), "the second Save replaces it");
    assert_eq!(app.book().get("sq").map(|m| m.text.clone()), Some("F0.2".into()));
    app.stop();
    rig.stop();
}

#[test]
fn edit_then_delete_needs_two_clicks() {
    let (rig, app, _surface, _timeline) = rig_and_app();
    let mut input = app.input();
    save_macro(&mut input, &app, Kind::Moves, "zz", "F0.1");
    save_macro(&mut input, &app, Kind::Moves, "zzz", "@zz F0.1");
    click(&mut input, &app, PanelButton::MacroEdit);
    assert!(app.state().macros.edit, "Edit lights up");
    click(&mut input, &app, PanelButton::Macro(slot(&app, "zz")));
    let state = app.state();
    assert!(!state.macros.edit, "edit mode is over once a macro opens");
    let w = writer(&app);
    assert_eq!((w.name.as_str(), w.text.as_str(), w.delete), ("zz", "F0.1", Some(false)));
    assert!(state.visible().contains(&PanelButton::Delete));
    // Saving it again under its own name asks first, too.
    type_into(&mut input, &app, Field::Text, " F0.1");
    click(&mut input, &app, PanelButton::Save);
    assert!(writer(&app).summary.contains("replace zz?"), "{}", writer(&app).summary);
    assert_eq!(app.book().get("zz").map(|m| m.text.clone()), Some("F0.1".into()), "not replaced on the first Save");
    click(&mut input, &app, PanelButton::Save);
    assert_eq!(app.book().get("zz").map(|m| m.text.clone()), Some("F0.1 F0.1".into()), "replaced on the second");
    click(&mut input, &app, PanelButton::MacroEdit);
    click(&mut input, &app, PanelButton::Macro(slot(&app, "zz")));
    click(&mut input, &app, PanelButton::Delete);
    assert_eq!(writer(&app).delete, Some(true));
    assert_eq!(app.state().label(PanelButton::Delete), "Click again to delete");
    click(&mut input, &app, PanelButton::Preview);
    assert_eq!(writer(&app).delete, Some(false), "anything else leaves it");
    click(&mut input, &app, PanelButton::Delete);
    click(&mut input, &app, PanelButton::Delete);
    assert!(app.state().writer.is_none(), "deleted and closed");
    assert!(app.book().get("zz").is_none());
    let note = app.state().note.unwrap_or_default();
    assert!(note.contains("deleted zz") && note.contains("zzz"), "names what used it: {note}");
    click(&mut input, &app, PanelButton::Macro(slot(&app, "zzz")));
    until("zzz to refuse", || app.controls().status().last_error.is_some());
    assert!(app.controls().status().last_error.unwrap_or_default().contains("zz is missing"));

    // A built-in opens as a copy to save under a new name: no Delete.
    click(&mut input, &app, PanelButton::MacroEdit);
    click(&mut input, &app, PanelButton::Macro(slot(&app, "happy")));
    let w = writer(&app);
    assert_eq!((w.name.as_str(), w.kind, w.delete), ("happy-copy", Kind::Sound, None));
    app.stop();
    rig.stop();
}

#[test]
fn try_on_robot_plays_without_saving() {
    let (rig, app, _surface, timeline) = rig_and_app();
    let mut input = app.input();
    let start = rig.sim.pose();
    click(&mut input, &app, PanelButton::MacroNew);
    type_into(&mut input, &app, Field::Text, "F0.1");
    type_into(&mut input, &app, Field::Name, "tryme");
    click(&mut input, &app, PanelButton::Try);
    until_moves_done(&app, &rig, &timeline, 1);
    let end = rig.sim.pose();
    let moved = (end.x - start.x).hypot(end.y - start.y);
    assert!((moved - 0.1).abs() < 0.02, "moved {moved} m");
    assert!(app.state().writer.is_some(), "the writer stays open");
    assert!(app.book().get("tryme").is_none(), "nothing saved");
    click(&mut input, &app, PanelButton::Cancel);
    assert!(app.state().writer.is_none());
    assert!(app.book().get("tryme").is_none());
    app.stop();
    rig.stop();
}

#[test]
fn rec_records_driving_into_a_draft() {
    let (rig, app, _surface, timeline) = rig_and_app();
    let mut input = app.input();
    click(&mut input, &app, PanelButton::MacroRec);
    assert!(app.state().macros.rec, "Rec lights up");
    click(&mut input, &app, PanelButton::Move(Motion::Forward));
    until_moves_done(&app, &rig, &timeline, 1);
    click(&mut input, &app, PanelButton::Move(Motion::TurnLeft));
    until_moves_done(&app, &rig, &timeline, 2);
    type_into(&mut input, &app, Field::Move, "F0.2");
    press_key(&mut input, Key::ENTER);
    until_moves_done(&app, &rig, &timeline, 3);
    click(&mut input, &app, PanelButton::MacroRec);
    let state = app.state();
    assert!(!state.macros.rec);
    let w = writer(&app);
    assert_eq!(w.text, "F0.3 L30 F0.2");
    assert!(w.ok, "{}", w.summary);
    assert_eq!(state.focus, Some(Field::Name), "ready to name");
    app.stop();
    rig.stop();
}

/// Nine move macros of the session, m1 to m9, straight into the book.
fn nine_macros(app: &App) {
    let mut book = app.book();
    for i in 1..=9 {
        let m = book.draft_moves(&format!("m{i}"), "F0.1").unwrap_or_else(|e| unreachable!("{e}"));
        book.save(m, false).unwrap_or_else(|e| unreachable!("{e}"));
    }
}

#[test]
fn filters_and_pages() {
    let (rig, app, _surface, _timeline) = rig_and_app();
    let mut input = app.input();
    nine_macros(&app);
    let row = app.state().macros;
    assert_eq!(row.filter, Filter::All);
    assert_eq!(row.page_label, "page 1 of 3 · 20 macros");
    let first = ["happy", "sad", "alarm", "nod", "shake", "m1", "m2", "m3"];
    assert_eq!(shown(&app), first, "pins first, then the saved ones A to Z");
    click(&mut input, &app, PanelButton::PageNext);
    assert_eq!(shown(&app), ["m4", "m5", "m6", "m7", "m8", "m9", "confused", "curious"]);
    click(&mut input, &app, PanelButton::PageNext);
    assert_eq!(shown(&app), ["excited", "hello", "look-around", "twinkle"]);
    assert_eq!(app.state().macros.page_label, "page 3 of 3 · 20 macros");
    click(&mut input, &app, PanelButton::PageNext);
    assert_eq!(app.state().macros.page_label, "page 3 of 3 · 20 macros", "the last page stays");
    click(&mut input, &app, PanelButton::Filter(Filter::Letters));
    let row = app.state().macros;
    assert_eq!(row.page_label, "page 1 of 5 · 37 macros", "a filter goes back to page 1");
    assert_eq!(row.buttons.first().map(|b| b.name.as_str()), Some("0"), "digits sort before letters");
    click(&mut input, &app, PanelButton::PagePrev);
    assert_eq!(app.state().macros.page_label, "page 1 of 5 · 37 macros");
    click(&mut input, &app, PanelButton::Filter(Filter::Sounds));
    assert_eq!(shown(&app), ["happy", "sad", "alarm", "curious", "twinkle"]);
    click(&mut input, &app, PanelButton::Filter(Filter::Moves));
    assert_eq!(app.state().macros.page_label, "page 1 of 2 · 15 macros");
    app.stop();
    rig.stop();
}

#[test]
fn pin_moves_a_macro_to_page_one() {
    let (rig, app, _surface, _timeline) = rig_and_app();
    let mut input = app.input();
    nine_macros(&app);
    click(&mut input, &app, PanelButton::PageNext);
    click(&mut input, &app, PanelButton::MacroEdit);
    click(&mut input, &app, PanelButton::Macro(slot(&app, "m9")));
    assert!(!writer(&app).pinned);
    click(&mut input, &app, PanelButton::Pin);
    assert!(writer(&app).pinned);
    assert_eq!(app.state().label(PanelButton::Pin), "*Pin");
    click(&mut input, &app, PanelButton::Cancel);
    click(&mut input, &app, PanelButton::Filter(Filter::All));
    assert_eq!(shown(&app), ["happy", "sad", "alarm", "nod", "shake", "m9", "m1", "m2"], "pinned in the order pinned");
    assert!(app.state().macros.buttons[5].pinned);
    assert_eq!(app.state().macros.page_label, "page 1 of 3 · 20 macros");
    // A draft is pinned once it is saved.
    click(&mut input, &app, PanelButton::MacroNew);
    type_into(&mut input, &app, Field::Text, "F0.1");
    type_into(&mut input, &app, Field::Name, "aa");
    click(&mut input, &app, PanelButton::Pin);
    assert!(writer(&app).pinned);
    click(&mut input, &app, PanelButton::Save);
    assert_eq!(shown(&app)[6], "aa");
    app.stop();
    rig.stop();
}

#[test]
fn sound_tab_piano_roll_has_one_bar_per_note() {
    let (rig, app, _surface, timeline) = rig_and_app();
    until("the camera session", || rig.camera.connected());
    let mut input = app.input();
    click(&mut input, &app, PanelButton::MacroNew);
    click(&mut input, &app, PanelButton::Tab(Kind::Sound));
    assert_eq!(writer(&app).kind, Kind::Sound);
    assert_eq!(input.text("C5 C5 G5 G5 A5 A5 G5:2 /normal\n"), Ok(()));
    let w = writer(&app);
    assert_eq!(w.summary, "7 notes · 2.0 s");
    let Preview::Notes(notes) = &w.preview else { unreachable!("a piano roll: {:?}", w.preview) };
    assert_eq!(piano_bars(notes, app.panel().preview_rect()).len(), 7, "one bar a note");
    type_into(&mut input, &app, Field::Name, "twinkle2");
    click(&mut input, &app, PanelButton::Save);
    click(&mut input, &app, PanelButton::Filter(Filter::Sounds));
    assert!(app.state().macros.buttons.iter().any(|b| b.name == "twinkle2" && b.kind == Kind::Sound));
    click(&mut input, &app, PanelButton::Macro(slot(&app, "twinkle2")));
    until("the robot to hear it", || rig.heard_samples() > 0);
    let sounds = timeline.rows("sound");
    assert_eq!(sounds.last().map(|r| (r["sound"].clone(), r["ok"].clone())), Some((json!("twinkle2"), json!(true))));
    // A bad note is named.
    click(&mut input, &app, PanelButton::MacroNew);
    click(&mut input, &app, PanelButton::Tab(Kind::Sound));
    assert_eq!(input.text("C5 H9\n"), Ok(()));
    assert!(writer(&app).summary.contains("\"H9\""), "{}", writer(&app).summary);
    app.stop();
    rig.stop();
}

/// Bigger than any Opus packet of silence from the up lane (about 21 bytes), smaller than 20 ms of
/// a loud tone.
const LOUD: usize = 50;

#[test]
fn the_model_hears_our_sound_through_the_mixer() {
    let (audio, samples) = skydive::audio_in(mixer::RATE);
    let mixer = Mixer::into_audio_in(audio);
    let ours = mixer.source_with_backlog("ours", Duration::from_secs(12));
    let (rig, app, surface, _timeline) = rig_and_app_full(Bounds::default(), &MacroFiles::default(), |mut parts| {
        parts.speaker = Arc::new(HeardSpeaker::new(parts.speaker, ours));
        parts
    });
    until("the camera session", || rig.camera.connected());
    let fake = FakeSkydive::start(Script::press_a());
    let config = Config::builder()
        .surface(surface)
        .input(app.input())
        .credentials(Credentials::Fake)
        .endpoint(fake.endpoint())
        .loopback()
        .connect_timeout(DEADLINE)
        .audio_in(samples)
        .build()
        .unwrap_or_else(|e| unreachable!("config: {e}"));
    mixer.start().unwrap_or_else(|e| unreachable!("mixer: {e}"));
    let call = skydive::start(config).unwrap_or_else(|e| unreachable!("call: {e}"));
    until("the call to open", || call.status().open);
    assert_eq!(fake.audio().len(), 0, "nothing heard before anything plays: no made-up silence");

    app.click(PanelButton::Sound(Sound::Happy));
    until("the model to hear the sound", || fake.audio().iter().filter(|p| p.len > LOUD).count() >= 10);
    until("the robot to hear it too", || rig.heard_samples() > 0);
    assert!(mixer.blocks() >= 10);
    let report = call.end();
    assert_eq!(report.reason.as_deref(), Some("user_stop"), "{report:?}");
    mixer.stop();
    app.stop();
    rig.stop();
}

#[test]
fn at_name_and_note_name_play_from_the_move_line() {
    let (rig, app, _surface, timeline) = rig_and_app_with(port_os_bounds(), &MacroFiles::default());
    until("the camera session", || rig.camera.connected());
    let mut input = app.input();
    save_macro(&mut input, &app, Kind::Moves, "wiggle", WIGGLE);
    type_into(&mut input, &app, Field::Move, "\u{266a}happy @wiggle");
    press_key(&mut input, Key::ENTER);
    until_moves_done(&app, &rig, &timeline, 5);
    until("the robot to hear happy", || rig.heard_samples() > 0);
    assert_eq!(app.controls().status().last_error, None);
    assert_eq!(app.field_text(Field::Move), "", "a line that ran is cleared");
    type_into(&mut input, &app, Field::Move, "@nope");
    press_key(&mut input, Key::ENTER);
    until("the error", || app.controls().status().last_error.is_some());
    assert!(app.controls().status().last_error.unwrap_or_default().contains("nope is missing"));
    app.stop();
    rig.stop();
}

#[test]
fn the_guide_names_pinned_macros_and_the_count() {
    let (rig, app, _surface, _timeline) = rig_and_app();
    let guide = app.guide();
    assert!(guide.len() < 600, "{} characters: {guide}", guide.len());
    assert!(guide.contains("Pinned macros: happy, sad, alarm, nod, shake; 6 more and 37 letters"), "{guide}");
    assert!(guide.contains("New opens the writer"), "{guide}");
    nine_macros(&app);
    for i in 1..=3 {
        app.book().pin(&format!("m{i}"), true).unwrap_or_else(|e| unreachable!("{e}"));
    }
    let guide = app.guide();
    assert!(guide.len() < 600, "{} characters: {guide}", guide.len());
    assert!(guide.contains("Pinned macros: happy, sad, alarm, nod, shake, m1, m2, m3; 12 more"), "{guide}");
    app.stop();
    rig.stop();
}

#[test]
fn a_session_keeps_its_macros_in_macros_json() {
    let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    let path = dir.path().join("macros.json");
    let files = MacroFiles { own: Some(path.clone()), shared: None };
    let (rig, app, _surface, _timeline) = rig_and_app_with(Bounds::default(), &files);
    let mut input = app.input();
    assert!(!path.exists(), "nothing is written before a save");
    save_macro(&mut input, &app, Kind::Moves, "kept", "F0.1 L90");
    assert!(path.exists());
    app.stop();
    rig.stop();
    let (rig, app, _surface, _timeline) = rig_and_app_with(Bounds::default(), &files);
    assert_eq!(app.book().get("kept").map(|m| m.text.clone()), Some("F0.1 L90".into()));
    app.stop();
    rig.stop();
}

/// `PORTOS` (spec 3.5): about 90 s of driving at full size, more than a plain macro's 60 s.
fn save_portos(app: &App) {
    let mut book = app.book();
    let word = book.draft_moves("PORTOS", "@P @O @R @T @gap @O @S").unwrap_or_else(|e| unreachable!("{e}"));
    assert!(word.moves_ms() > 60_000 && word.moves_ms() <= 120_000, "{} ms", word.moves_ms());
    book.save(word, false).unwrap_or_else(|e| unreachable!("{e}"));
}

/// Waits for a macro to be queued and driving, with more than `ms` still to go and no error, then
/// stops it and waits for the robot to stand still.
fn queued_then_stop(app: &App, rig: &SimRig, what: &str, ms: u32) {
    until(what, || {
        let s = app.controls().status();
        assert_eq!(s.last_error, None, "{what}");
        s.queued_ms > ms && s.running.is_some()
    });
    app.controls().stop();
    until("the queue to clear", || {
        let s = app.controls().status();
        s.queued_ms == 0 && s.running.is_none() && !rig.sim.moving()
    });
}

#[test]
fn a_word_over_60_s_plays_from_its_button() {
    let (rig, app, _surface, _timeline) = rig_and_app();
    let mut input = app.input();
    save_portos(&app);
    click(&mut input, &app, PanelButton::Macro(slot(&app, "PORTOS")));
    queued_then_stop(&app, &rig, "PORTOS queued from its button", 60_000);
    app.stop();
    rig.stop();
}

#[test]
fn a_lone_at_name_plays_as_a_macro_and_a_mixed_line_keeps_the_line_cap() {
    let (rig, app, _surface, _timeline) = rig_and_app();
    let mut input = app.input();
    save_portos(&app);
    type_into(&mut input, &app, Field::Move, "@P");
    press_key(&mut input, Key::ENTER);
    queued_then_stop(&app, &rig, "@P queued (about 15 s)", 6_000);
    assert_eq!(app.field_text(Field::Move), "");
    type_into(&mut input, &app, Field::Move, "@PORTOS*0.5");
    press_key(&mut input, Key::ENTER);
    queued_then_stop(&app, &rig, "@PORTOS*0.5 queued", 6_000);
    type_into(&mut input, &app, Field::Move, "F0.3 @P");
    press_key(&mut input, Key::ENTER);
    until("the line refused", || app.controls().status().last_error.is_some());
    let e = app.controls().status().last_error.unwrap_or_default();
    assert!(e.contains("queue full") && e.contains("@P"), "{e}");
    assert_eq!(app.field_text(Field::Move), "F0.3 @P", "a refused line stays to be fixed");
    app.stop();
    rig.stop();
}

#[test]
fn new_over_an_unsaved_draft_asks_first() {
    let (rig, app, _surface, _timeline) = rig_and_app();
    let mut input = app.input();
    click(&mut input, &app, PanelButton::MacroNew);
    click(&mut input, &app, PanelButton::MacroNew);
    assert_eq!(app.state().note, None, "an empty draft is not asked about");
    assert_eq!(input.text("F0.3 L90"), Ok(()));
    click(&mut input, &app, PanelButton::MacroNew);
    assert_eq!(writer(&app).text, "F0.3 L90", "the draft stays");
    assert!(app.state().note.unwrap_or_default().contains("click New again"));
    click(&mut input, &app, PanelButton::MacroNew);
    assert_eq!(writer(&app).text, "", "dropped on the second click");
    // Anything in between forgets the first click.
    assert_eq!(input.text("F0.1"), Ok(()));
    click(&mut input, &app, PanelButton::MacroNew);
    click(&mut input, &app, PanelButton::Preview);
    click(&mut input, &app, PanelButton::MacroNew);
    assert_eq!(writer(&app).text, "F0.1");
    app.stop();
    rig.stop();
}

#[test]
fn a_saved_sound_may_last_10_s_but_the_notes_line_4_s() {
    let (rig, app, _surface, _timeline) = rig_and_app();
    let mut input = app.input();
    let long = ["C5"; 40].join(" ");
    click(&mut input, &app, PanelButton::MacroNew);
    click(&mut input, &app, PanelButton::Tab(Kind::Sound));
    type_into(&mut input, &app, Field::Text, &long);
    click(&mut input, &app, PanelButton::Preview);
    assert_eq!(writer(&app).summary, "40 notes · 10.0 s");
    type_into(&mut input, &app, Field::Name, "long");
    click(&mut input, &app, PanelButton::Save);
    assert!(app.book().get("long").is_some());
    type_into(&mut input, &app, Field::Notes, &["C5"; 17].join(" "));
    press_key(&mut input, Key::ENTER);
    assert!(app.state().note.unwrap_or_default().contains("at most 16"), "{:?}", app.state().note);
    app.stop();
    rig.stop();
}

#[test]
fn a_bad_macros_file_is_named_on_the_panel() {
    let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    let path = dir.path().join("macros.json");
    std::fs::write(&path, r#"{"version":1,"macros":[{"name":"x","#).unwrap_or_else(|e| unreachable!("{e}"));
    let files = MacroFiles { own: Some(path.clone()), shared: None };
    let (rig, app, _surface, timeline) = rig_and_app_with(Bounds::default(), &files);
    let note = app.state().note.unwrap_or_default();
    assert!(note.contains("macros.json") && note.contains("not valid JSON"), "{note}");
    let rows = timeline.rows("macros");
    assert!(rows.iter().any(|r| r.to_string().contains("not valid JSON")), "{rows:?}");
    assert_eq!(app.book().names().len(), 5 + 6 + 37, "the built-ins only");
    app.stop();
    rig.stop();
}

#[test]
fn a_line_about_a_task_clears_the_error_of_a_refused_one() {
    let (rig, app, _surface, _timeline) = rig_and_app();
    app.on_line(|line| match line {
        "done 1" => Some(Ok("task 1 is done".into())),
        "done 9" => Some(Err("there is no task 9".into())),
        _ => None,
    });
    app.run_line("W3 W3 W3");
    let error = app.state().status.last_error;
    assert!(error.as_deref().is_some_and(|e| e.contains("9.0 s of moves and waits, at most 6.0 s")), "{error:?}");
    app.run_line("done 9");
    assert_eq!(app.state().status.last_error, error, "one that is not taken either clears nothing");
    app.run_line("done 1");
    assert_eq!(app.state().status.last_error, None);
    app.stop();
    rig.stop();
}

#[test]
fn the_view_sees_the_frames_the_call_encodes() {
    let rig = SimRig::start(World::demo(), Bounds::default()).unwrap_or_else(|e| unreachable!("rig: {e}"));
    until("the first camera picture over WebRTC", || rig.camera.frames_received() > 0);
    let (surface, frames) = skydive::surface(PANEL);
    let sent_size = surface.picture_size();
    let app = App::start(rig.parts(), frames.clone(), Panel::new(PANEL.width, PANEL.height), Arc::new(Timeline::memory()))
        .unwrap_or_else(|e| unreachable!("app: {e}"));
    // Headless: the window is never opened; the view only takes the pictures.
    let view = View::new(false);
    let tap = view.clone();
    app.on_frame(move |w, h, rgba| tap.show(w, h, rgba));
    let before = frames.counts();
    let fake = FakeSkydive::start(Script::press_a());
    let config = Config::builder()
        .surface(surface)
        .input(app.input())
        .credentials(Credentials::Fake)
        .endpoint(fake.endpoint())
        .loopback()
        .connect_timeout(DEADLINE)
        .build()
        .unwrap_or_else(|e| unreachable!("config: {e}"));
    let call = skydive::start(config).unwrap_or_else(|e| unreachable!("call: {e}"));
    until("pictures sent to the model", || call.status().frames_sent > 0);
    until("pictures in the view", || view.frames() > 0);
    let frame = view.take().unwrap_or_else(|| unreachable!("a picture waits"));
    assert_eq!((frame.width, frame.height), (sent_size.width, sent_size.height), "the size the call encodes");
    assert_eq!(frame.rgba.len(), PANEL.width as usize * PANEL.height as usize * 4);
    let report = call.end();
    assert!(report.frames_sent > 0);
    app.stop();
    // Every picture handed to the call went to the view too, and only those (one may have been
    // handed over just before `before` was read and shown just after the tap was set).
    let (pushed, dropped) = frames.counts();
    let handed = pushed + dropped - before.0 - before.1;
    assert!(view.frames() == handed || view.frames() == handed + 1, "{} shown, {handed} handed to the call", view.frames());
    rig.stop();
}
