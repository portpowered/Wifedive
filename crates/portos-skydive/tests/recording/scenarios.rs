//! Run the owner replay checks against generated calls, with no real desktop or account.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use portos_skydive::worker::Session;
use portos_skydive_input::command::Button;
use portos_skydive_input::coords::{DisplayRect, Mapper, Picture, ScreenPx, screen_to_desktop};
use portos_skydive_input::edge::{Kind, PhysicalInput, Scope};
use portos_skydive_input::executor::EpochMaps;
use portos_skydive_input::fake::SinkEvent;
use portos_skydive_input::sink::KeyPhase;
use portos_skydive_session::edge::capture::{CaptureLane, fake};
use portos_skydive_session::edge::hooks::{FakeHooks, FakePhysical};
use portos_skydive_session::recording::Recording;
use portos_skydive_session::session::OutputOptions;
use portos_testkit::TestHome;
use portos_testkit::skydive::{FakeSkydive, Script, Step};
use serde_json::{Value, json};

use super::display::{LEGACY_DISPLAY, fake_desktop};
use super::{Interactive, call, checks, g1, timing, wait_until};

const PIANO_PROMPT: &str = "Play a short tune on the piano, for example C E G C, using the letter keys or clicking the piano keys.";

fn session(fake: &FakeSkydive, dir: &Path, display: DisplayRect) -> (Session, FakePhysical) {
    let endpoint = fake.endpoint();
    let data_dir = dir.to_owned();
    let (hooks, physical) = FakeHooks::new();
    let hooks = Mutex::new(Some(hooks));
    let make = Box::new(move || {
        let (mut deps, _) = call::deps(&endpoint);
        deps.hooks = Box::new(hooks.lock().unwrap().take().unwrap());
        let frames = Arc::new(Mutex::new(fake::Script {
            display: (display.width, display.height),
            dpi: display.dpi,
            h264: fake::H264::Decodable,
            ..fake::Script::default()
        }));
        let maps = Arc::new(EpochMaps::new());
        deps.input = Box::new(fake_desktop(maps.clone()).0);
        deps.media = Box::new(CaptureLane::spawn(fake::builder(frames), maps).unwrap());
        deps.output = OutputOptions { data_dir: Some(data_dir.clone()), record: true, trace: false, ..OutputOptions::default() };
        Ok(deps)
    });
    (Session::new(make, Box::new(Interactive)), physical)
}

fn await_client(kind: &str) -> Step {
    Step::AwaitClient { type_: kind.into(), timeout: call::LIMIT }
}

fn batch(seq: u64, id: &str, command: Value) -> Step {
    Step::SendFresh(json!({"type":"computer.commands","batch_seq":seq,
        "updates":[{"op":"ready","command_id":id,"command":command}]}))
}

fn check(session: &Session, scenario: &str) -> Vec<char> {
    let status = session.status().to_json();
    let path = Path::new(status["recording"]["path"].as_str().unwrap());
    session.end().unwrap();
    let mut reader = Recording::open(path).unwrap();
    g1::check_scenario(&mut reader, scenario)
}

fn piano_script() -> Script {
    let mut script = Script::input_text();
    script.steps.extend([
        await_client("input.text.append"),
        Step::Send(json!({"type":"memory.update","update":{"update_id":"piano-update","base_revision":0,"next_task_id":1,
            "tasks":[],"files":[],"delete_task_ids":[],"delete_file_ids":[]}})),
        await_client("memory.updated"),
    ]);
    script
}

#[test]
fn piano_replay_scores_notes_from_the_fake_desktop() {
    let home = TestHome::new();
    let mut script = piano_script();
    script.steps.extend([
        batch(1, "piano-c", json!({"type":"computer.press","key":"a"})),
        await_client("computer.command.results"),
        batch(2, "piano-move", json!({"type":"computer.move","x":{"absolute":450},"y":{"absolute":340}})),
        await_client("computer.command.results"),
        batch(3, "piano-e", json!({"type":"computer.click","button":"left"})),
        await_client("computer.command.results"),
    ]);
    let fake = FakeSkydive::start(script);
    let (session, _) = session(&fake, home.path(), LEGACY_DISPLAY);
    session.say(PIANO_PROMPT.into()).unwrap();
    wait_until(|| fake.script_finished());
    assert_eq!(check(&session, "piano").len(), 2);
}

#[test]
fn piano_replay_scores_mouse_only_at_a_second_resolution_and_dpi() {
    let home = TestHome::new();
    let display = DisplayRect::new(0, 0, 1600, 900, 144);
    let mapper = Mapper::new(display).unwrap();
    let mut script = piano_script();
    // At 150% scaling the middle click lands in a gap. At 100% it would play A again.
    for (i, x) in [180, 230, 516].into_iter().enumerate() {
        let seq = u64::try_from(i).unwrap() * 2 + 1;
        let (x, y) = mapper.screen_to_picture(Picture::Context, ScreenPx { x, y: 450 }).unwrap();
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "mapped picture coordinates are bounded and nonnegative"
        )]
        let (x, y) = (x.round() as u32, y.round() as u32);
        script.steps.extend([
            batch(seq, &format!("move-{i}"), json!({"type":"computer.move","x":{"absolute":x},"y":{"absolute":y}})),
            await_client("computer.command.results"),
            batch(seq + 1, &format!("click-{i}"), json!({"type":"computer.click","button":"left"})),
            await_client("computer.command.results"),
        ]);
    }
    let fake = FakeSkydive::start(script);
    let (session, _) = session(&fake, home.path(), display);
    session.say(PIANO_PROMPT.into()).unwrap();
    wait_until(|| fake.script_finished());
    assert_eq!(check(&session, "piano-mouse"), ['a', 'd']);
}

#[test]
fn barge_in_replay_interrupts_the_executor_and_releases_the_held_key() {
    let home = TestHome::new();
    let mut script = Script::input_text();
    let future = portos_skydive_session::clock::now().0.saturating_add(10_000_000_000);
    script.steps.extend([
        await_client("input.text.append"),
        batch(1, "hold-piano", json!({"type":"computer.hold","key":"a"})),
        await_client("computer.command.results"),
        batch(2, "wait-held", json!({"type":"computer.wait","timestamp":Duration::from_nanos(future).as_secs_f64()})),
    ]);
    let fake = FakeSkydive::start(script);
    let (session, physical) = session(&fake, home.path(), LEGACY_DISPLAY);
    session.say("Hold the piano key.".into()).unwrap();
    wait_until(|| fake.script_finished() && session.status().to_json()["busy"] == true);
    assert!(physical.send(PhysicalInput { scope: Scope::Pointer, kind: Kind::Motion, at: Instant::now() }));
    wait_until(|| {
        fake.received()
            .iter()
            .any(|msg| msg["results"].as_array().into_iter().flatten().any(|r| r["status"] == "interrupted" && r["code"] == "user_input"))
    });
    check(&session, "barge-in");
}

const PIANO_KEYS: [char; 8] = ['a', 's', 'd', 'f', 'g', 'h', 'j', 'k'];

// Fullscreen piano.html uses CSS pixels at 100% browser zoom. Use the same flex
// sizes, including the key borders, gaps and three vertical space-between gaps.
fn piano_key(cursor: ScreenPx, display: DisplayRect) -> Option<char> {
    const PADDING: f64 = 30.0;
    const KEY_GAP: f64 = 8.0;
    const KEY_WIDTH: f64 = 154.0;
    const TOP_PADDING: f64 = 18.0;
    const TITLE: f64 = 36.0;
    const STATUS: f64 = 30.0;
    const HINT: f64 = 42.0;
    let viewport = screen_to_desktop((f64::from(display.width), f64::from(display.height)), &display);
    let cursor = screen_to_desktop((f64::from(cursor.x) - f64::from(display.left), f64::from(cursor.y) - f64::from(display.top)), &display);
    let width = ((viewport.dx - 2.0 * PADDING - 7.0 * KEY_GAP) / 8.0).clamp(0.0, KEY_WIDTH);
    let mut left = (viewport.dx - 8.0 * width - 7.0 * KEY_GAP) / 2.0;
    let height = (viewport.dy - TOP_PADDING) * 0.6;
    let space = ((viewport.dy - TOP_PADDING - TITLE - STATUS - height - HINT) / 3.0).max(0.0);
    let top = TOP_PADDING + TITLE + STATUS + 2.0 * space;
    if !(top..top + height).contains(&cursor.dy) {
        return None;
    }
    PIANO_KEYS.into_iter().find(|_| {
        let hit = (left..left + width).contains(&cursor.dx);
        left += width + KEY_GAP;
        hit
    })
}

fn piano_keys(events: &[SinkEvent], displays: &[(usize, DisplayRect)]) -> Vec<char> {
    let mut down = Vec::new();
    let mut cursor = ScreenPx { x: 100, y: 100 };
    let mut keys = Vec::new();
    let mut changes = displays.iter().peekable();
    let mut display = None;
    for (i, event) in events.iter().enumerate() {
        while changes.peek().is_some_and(|(at, _)| *at == i) {
            display = changes.next().map(|(_, display)| *display);
        }
        match *event {
            SinkEvent::Key(key, false) => down.retain(|held| *held != key),
            SinkEvent::Key(key, true) if !down.contains(&key) => {
                let c = char::from_u32(u32::from(key.vk)).unwrap_or_default().to_ascii_lowercase();
                if PIANO_KEYS.contains(&c) {
                    down.push(key);
                    keys.push(c);
                }
            }
            SinkEvent::Char(c, KeyPhase::Tap | KeyPhase::Down) if PIANO_KEYS.contains(&c.to_ascii_lowercase()) => {
                keys.push(c.to_ascii_lowercase());
            }
            SinkEvent::Move(point) => cursor = point,
            SinkEvent::Button(Button::Left, true) => {
                keys.extend(display.and_then(|display| piano_key(cursor, display)));
            }
            _ => {}
        }
    }
    keys
}

pub(super) fn score_piano(mut wire: Vec<Value>, input: &[SinkEvent], displays: &[(usize, DisplayRect)]) -> Vec<char> {
    assert!(!displays.is_empty(), "piano replay needs a recording with display geometry");
    let keys = piano_keys(input, displays);
    // The piano gate's checks are in the private piano recording's manifest; without it the keys
    // are returned unscored (the skip line is printed).
    let Some(text) = crate::private_goldens::read("piano/manifest.json") else { return keys };
    let manifest: Value = serde_json::from_str(&text).unwrap();
    let checks = manifest["recordings"]["real-server-piano-151"]["checks"].as_array().unwrap();
    let notes = keys.len();
    for row in &mut wire {
        if row["type"] == "memory.update" && row["data"]["update"].is_null() {
            row["data"]["update"]["update_id"] = row["data"]["chunk"]["update_id"].clone();
        }
    }
    let metrics = json!({"app_log":{"piano_notes":notes}, "derived":timing::derived(&wire)});
    for check in checks {
        assert!(
            matches!(checks::eval_raw(check, checks::Traces { client: &wire, server: &[] }, &metrics), checks::Outcome::Pass(_)),
            "piano golden check failed: {} ({} note events)",
            check["id"],
            notes
        );
    }
    keys
}
