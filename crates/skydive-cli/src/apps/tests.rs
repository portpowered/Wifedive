#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;
use droid_apps::me::Profile;
use portos_cloud::controller::ControllerError;
use portos_testkit::skydive::{FakeSkydive, Script};
use serde_json::Value;
use skydive_roborock::portos::Messenger;
use std::sync::Arc;

fn gesture(panel: &mut Panel, start: Point, end: Option<Point>) {
    panel.action(Action::Pointer(start)).unwrap();
    panel.action(Action::Button(true)).unwrap();
    if let Some(p) = end {
        panel.action(Action::Pointer(p)).unwrap();
    }
    panel.action(Action::Button(false)).unwrap();
}

#[test]
fn tabs_share_saved_images_and_recordings_across_restarts() {
    let root = tempfile::tempdir().unwrap();
    let mut panel = Panel::new(Memory::open(root.path()).unwrap(), Device::Local, Tab::Clicker);
    panel.draw();
    gesture(&mut panel, (450, 340), None);
    gesture(&mut panel, (660, 35), None);
    gesture(&mut panel, (870, 35), None);
    let clip = panel.memory.clip.as_mut().unwrap();
    clip.frame(&panel.pixels).unwrap();
    clip.audio(&[1, -2], Instant::now()).unwrap();
    gesture(&mut panel, (870, 35), None);
    assert!(panel.memory.clip.is_none());
    gesture(&mut panel, (590, 605), None);
    assert_eq!(panel.tab(), Tab::Notes);
    panel.action(Action::Text("first picture".into())).unwrap();
    gesture(&mut panel, (765, 505), None);
    gesture(&mut panel, (65, 120), Some((400, 260)));
    gesture(&mut panel, (155, 505), None);
    gesture(&mut panel, (160, 170), Some((330, 230)));
    let path = panel.memory.finish(0).unwrap().unwrap();
    drop(panel);
    let m = Memory::open(root.path()).unwrap();
    assert_eq!(m.board.count, 1);
    assert_eq!(m.board.notebook.page.text, "first picture");
    assert_eq!(m.board.notebook.page.pins, [(0, (389, 250))]);
    assert_eq!(m.board.notebook.page.lines, [[(160, 170), (330, 230)]]);
    assert_eq!(m.album.shown.len(), 1);
    assert_eq!(m.board.clips.len(), 1);
    assert!(path.join("00000000.png").is_file());
    assert_eq!(std::fs::read(path.join("audio.s16le")).unwrap(), [1, 0, 254, 255]);
    assert!(std::fs::read_to_string(path.join("timeline.jsonl")).unwrap().contains("end_ms"));
}

fn click(panel: &mut Panel, at: Point) {
    panel.draw();
    gesture(panel, at, None);
}

fn write(panel: &mut Panel, text: &str) {
    panel.action(Action::Text(text.into())).unwrap();
}

fn run_args(more: &[&str]) -> Box<RunArgs> {
    use clap::Parser;
    let cli = crate::Cli::parse_from(["wifedive", "run"].iter().chain(more));
    let crate::Command::Run(args) = cli.command else { panic!("not a run") };
    args
}

/// Where the buttons of the Me tab are.
const NAME: Point = (500, 90);
const BEHAVIOR: Point = (250, 178);
const LOW: Point = (150, 130);
const SAVE: Point = (70, 525);

#[test]
fn an_agent_changes_what_it_is_told_from_the_next_start_on() {
    let root = tempfile::tempdir().unwrap();
    let mut p = Panel::new(Memory::open(root.path()).unwrap(), Device::Local, Tab::Piano);
    click(&mut p, (850, 605));
    assert_eq!(p.tab(), Tab::Me);
    write(&mut p, "Hum while you look.");
    click(&mut p, NAME);
    write(&mut p, "Roverr");
    p.action(Action::Key(skydive::Key::BACKSPACE)).unwrap();
    click(&mut p, LOW);
    click(&mut p, SAVE);
    assert_eq!(p.message, "From the next session: new name, instructions, thinking. Save again to do it");
    assert_eq!(p.memory.profile, Profile::default(), "the first click only asks");
    click(&mut p, SAVE);
    assert_eq!(p.message, "Saved for your next session");
    assert!(!me::told(&p.memory.running).contains("Rover"), "this session keeps what it has");
    drop(p);

    let m = Memory::open(root.path()).unwrap();
    let told = me::told(&m.running);
    assert!(told.contains("\n\nYour name is Rover.\n\nThe owner's standing instructions:\nHum while you look.\n\n"), "{told}");
    assert!(told.contains("Only operate devices") && told.ends_with("Never repeat uncertain moves."), "{told}");
    let args = |more: &[&str]| run_args(&[&["--application", "piano", "--new"], more].concat());
    assert_eq!(me::effort(&args(&[]), &m.running), Some(skydive::Effort::Low));
    assert_eq!(me::effort(&args(&["--effort", "high"]), &m.running), Some(skydive::Effort::High), "the command line wins");
    let running = me::started(m.running, &args(&["--instructions", "Play a tune."])).unwrap();
    let told = me::told(&running);
    assert!(told.starts_with("Play a tune.\n\nYour name is Rover."), "its own text takes the place of the built-in ones: {told}");

    // What it adds to the built-in behavior in such a run goes with that into the next.
    let mut m = Memory::open(root.path()).unwrap();
    m.running = running;
    let mut p = Panel::new(m, Device::Local, Tab::Me);
    click(&mut p, BEHAVIOR);
    write(&mut p, " Whistle.");
    click(&mut p, SAVE);
    click(&mut p, SAVE);
    let told = me::told(&Memory::open(root.path()).unwrap().running);
    assert!(told.contains("Only operate devices or record when requested.") && told.contains("expressions. Whistle.\n\n"), "{told}");
}

#[test]
fn what_could_not_be_saved_about_the_agent_stays_in_its_draft() {
    let root = tempfile::tempdir().unwrap();
    let mut p = Panel::new(Memory::open(root.path()).unwrap(), Device::Local, Tab::Me);
    click(&mut p, NAME);
    write(&mut p, "Rover");
    let saved = root.path().join("memories");
    std::fs::rename(&saved, root.path().join("away")).unwrap();
    click(&mut p, SAVE);
    click(&mut p, SAVE);
    assert!(p.message.starts_with("Not saved: "), "{}", p.message);
    std::fs::rename(root.path().join("away"), &saved).unwrap();
    click(&mut p, SAVE);
    // A click elsewhere is not the second one.
    click(&mut p, LOW);
    click(&mut p, SAVE);
    assert_eq!(p.memory.profile.name, "");
    click(&mut p, SAVE);
    assert_eq!(Memory::open(root.path()).unwrap().profile.name, "Rover");
}

#[test]
fn brightness_uses_port_os_percentage() {
    struct Light(mpsc::Sender<Value>);
    use portos_cloud::controller::{HoldCancel, HoldEnd, Sent};
    impl Messenger for Light {
        fn send_request(&self, _: &str, _: &str, _: Value, _: Duration) -> Result<Sent, ControllerError> {
            panic!("lights do not start a held session")
        }
        fn hold(&self, _: &str, _: &HoldCancel) -> Result<HoldEnd, ControllerError> {
            panic!("lights have no lease to hold")
        }
        fn send(&self, i: &str, m: &str, b: Value, _: Duration) -> Result<Value, ControllerError> {
            self.0.send(json!([i, m, b])).unwrap();
            Ok(Value::Null)
        }
    }
    let (tx, rx) = mpsc::channel();
    let root = tempfile::tempdir().unwrap();
    let mut panel = Panel::new(Memory::open(root.path()).unwrap(), Device::Lights(Arc::new(Light(tx))), Tab::Lights);
    panel.draw();
    gesture(&mut panel, (500, 310), None);
    assert_eq!(rx.try_recv().unwrap(), json!(["brightness","set-brightness",{"brightness":50}]));
    assert!(rx.try_recv().is_err());
}

#[test]
fn device_pcm_reaches_the_skydive_audio_track() {
    let root = tempfile::tempdir().unwrap();
    let mut memory = Memory::open(root.path()).unwrap();
    let fake = FakeSkydive::start(Script::press_a());
    let (surface, frames) = skydive::surface(skydive::Size::new(W, H));
    let (mic, samples) = skydive::audio_in(48000);
    let (tx, _rx) = mpsc::sync_channel(64);
    let config = Config::builder()
        .surface(surface)
        .audio_in(samples)
        .input(input::Input(tx, Arc::default()))
        .credentials(skydive::Credentials::Fake)
        .endpoint(fake.endpoint())
        .loopback()
        .build()
        .unwrap();
    let call = skydive::start(config).unwrap();
    let (tx, rx) = mpsc::channel();
    let pixels = vec![0; (W * H * 4) as usize];
    let deadline = Instant::now() + Duration::from_secs(30);
    // Pace the device at 20 ms per chunk. Silence produces much shorter Opus packets.
    while fake.audio().iter().filter(|p| p.len > 50).count() < 5 {
        assert!(Instant::now() < deadline, "no device audio at model server");
        let now = Instant::now();
        frames.push_at(Frame::Rgba { width: W, height: H, stride: W as usize * 4, pixels: &pixels }, now);
        let pcm = (0..960).map(|i| if i % 120 < 60 { 12000 } else { -12000 }).collect();
        tx.send(skydive_rtc::AudioChunk { pcm, received: now }).unwrap();
        let mut stats = AudioStats::default();
        drain_audio(&rx, Some(&mic), &mut memory, &mut stats).unwrap();
        assert_eq!(stats.samples, 960);
        std::thread::sleep(Duration::from_millis(20).saturating_sub(now.elapsed()));
    }
    assert!(call.audio_packets_sent() >= 5);
    let _ = call.end();
}

#[test]
fn piano_black_key_and_keyboard_produce_distinct_waves() {
    let root = tempfile::tempdir().unwrap();
    let mut panel = Panel::new(Memory::open(root.path()).unwrap(), Device::Local, Tab::Piano);
    panel.draw();
    gesture(&mut panel, (162, 210), None);
    panel.action(Action::Text("a".into())).unwrap();
    let sharp = std::fs::read(panel.memory.dir.join("note-1.wav")).unwrap();
    let natural = std::fs::read(panel.memory.dir.join("note-0.wav")).unwrap();
    assert!(sharp.starts_with(b"RIFF") && natural.starts_with(b"RIFF"));
    assert_ne!(natural, sharp);
}

#[test]
fn navigating_a_restored_note_does_not_insert_punctuation() {
    let root = tempfile::tempdir().unwrap();
    let mut panel = Panel::new(Memory::open(root.path()).unwrap(), Device::Local, Tab::Notes);
    panel.action(Action::Text("Photo".into())).unwrap();
    for key in [skydive::Key::from_vk(0x23), skydive::Key::ARROW_RIGHT, skydive::Key::ENTER] {
        panel.action(Action::Key(key)).unwrap();
    }
    assert_eq!(panel.memory.board.notebook.page.text, "Photo\n");
}

#[test]
fn camera_macros_survive_a_restart_but_pending_steps_do_not() {
    let root = tempfile::tempdir().unwrap();
    let mut panel = Panel::new(Memory::open(root.path()).unwrap(), Device::TestHead(ring::Scene::new()), Tab::RingCamera);
    panel.action(Action::Text("peek=left,pause,right".into())).unwrap();
    panel.action(Action::Key(skydive::Key::ENTER)).unwrap();
    assert!(!panel.head.active());
    panel.action(Action::Text("peek\n".into())).unwrap();
    assert!(panel.head.active());
    drop(panel);
    let mut m = Memory::open(root.path()).unwrap();
    assert_eq!(m.board.macros["peek"], "left,pause,right");
    for bad in ["home=up", "stop=down", "peek=peek", "../foo=right", "boom=left,,right", "peek=shake,shake,shake,shake,up"] {
        assert!(ring::define(&mut m, bad).is_err());
    }
    let mut head = ring::Head::simulation();
    assert!(!head.active());
    head.start(&m, "peek").unwrap();
    head.start(&m, "stop").unwrap();
    assert!(!head.active());
}

#[test]
fn ring_buttons_queue_exactly_one_step_then_stop_cancels_the_rest() {
    let root = tempfile::tempdir().unwrap();
    let mut panel = Panel::new(Memory::open(root.path()).unwrap(), Device::TestHead(ring::Scene::new()), Tab::RingCamera);
    panel.draw();
    gesture(&mut panel, (710, 291), None);
    panel.head.tick(&mut panel.device, &panel.memory).unwrap();
    assert_eq!(panel.head.offset, [15., 0.]);
    gesture(&mut panel, (718, 184), None);
    assert!(!panel.head.begin_finish(false));
    assert_eq!(panel.head.offset, [15., 0.]);
}

fn simulated_panel(root: &std::path::Path) -> Panel {
    let mut m = Memory::open(root).unwrap();
    m.library = ring::book::Library::open(&m, None).unwrap();
    let mut panel = Panel::new(m, Device::TestHead(ring::Scene::new()), Tab::RingCamera);
    panel.draw();
    panel
}
fn tap(panel: &mut Panel, x: u32, y: u32) {
    gesture(panel, (x, y), None);
}
#[test]
fn writer_preview_save_pin_edit_and_delete_are_separate_from_try() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("a");
    let mut p = simulated_panel(&path);
    tap(&mut p, 755, 225);
    tap(&mut p, 180, 411);
    p.action(Action::Text("R0.2 L0.2".into())).unwrap();
    tap(&mut p, 192, 485);
    p.action(Action::Text("pop".into())).unwrap();
    tap(&mut p, 308, 414);
    p.action(Action::Text("salute".into())).unwrap();
    tap(&mut p, 469, 411);
    tap(&mut p, 52, 523);
    assert!(p.message.contains("Local audio"), "{}", p.message);
    assert!(!p.head.active());
    assert!(p.memory.board.macros.is_empty());
    tap(&mut p, 311, 520);
    assert_eq!(p.memory.board.macros["salute"], "r0.2 l0.2|pop|0|100");
    assert!(!p.head.active());
    drop(p);
    let mut p = simulated_panel(&path);
    assert!(ring::book::pinned(&p.memory, "salute"));
    tap(&mut p, 837, 225);
    tap(&mut p, 716, 292);
    tap(&mut p, 180, 520);
    assert!(p.head.active());
    tap(&mut p, 680, 189);
    assert!(!p.head.active());
    tap(&mut p, 556, 520);
    assert!(p.memory.board.macros.contains_key("salute"));
    tap(&mut p, 556, 520);
    assert!(p.memory.board.macros.is_empty());
}

#[test]
fn scopes_references_lifecycle_and_conflicting_writers_fail_closed() {
    use ring::book::{change, compile, validate_cue};
    let root = tempfile::tempdir().unwrap();
    let mut a = simulated_panel(&root.path().join("a"));
    let mut b = simulated_panel(&root.path().join("b"));
    let m = &mut a.memory;
    change(m, "look", Some("|pop"), true, true).unwrap();
    assert!(change(&mut b.memory, "oops", Some("up"), false, true).is_err());
    assert!(b.memory.library.items.is_empty());
    let mut b = simulated_panel(&root.path().join("b"));
    assert_eq!(b.memory.library.items["look"], "|pop");
    assert!(validate_cue(m, "look").is_ok());
    for key in ["nod", "hello", "missing", "sad"] {
        assert!(validate_cue(m, key).is_err());
    }
    m.library.cues[1] = Some("look".into());
    assert!(change(m, "look", Some("left"), false, true).is_err());
    assert!(change(m, "look", None, false, true).is_err());
    change(m, "base", Some("up"), false, false).unwrap();
    change(m, "nested", Some("@base W0.2"), false, false).unwrap();
    for bad in ["@nested", "@missing", "@base", "R0", "U0.01", "R2.01", "W99999999", "left,,right", "|pop|0|200"] {
        assert!(change(m, "base", Some(bad), false, false).is_err(), "{bad}");
        assert_eq!(m.board.macros["base"], "up");
    }
    assert!(change(m, "base", None, false, false).is_err());
    assert!(compile(m, "@base", true).is_err());
    b.memory.board.macros.insert("look".into(), "down".into());
    assert!(validate_cue(&b.memory, "look").is_ok());
    change(&mut b.memory, "look", None, false, false).unwrap();
    assert!(ring::book::is_device(&b.memory, "look"));
}

#[test]
fn recording_command_and_sound_either_order_recompiles_after_restart() {
    for sound_first in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let mut p = simulated_panel(&root.path().join("a"));
        tap(&mut p, 915, 225);
        for sound in [sound_first, !sound_first] {
            if sound {
                tap(&mut p, 900, 360);
            } else {
                tap(&mut p, 706, 84);
            }
        }
        tap(&mut p, 915, 225);
        tap(&mut p, 313, 416);
        p.action(Action::Text("mix".into())).unwrap();
        tap(&mut p, 310, 522);
        assert_eq!(p.memory.board.clips, Vec::<String>::new());
        assert!(p.memory.board.macros.contains_key("mix"), "{}", p.message);
        let m = Memory::open(&root.path().join("a")).unwrap();
        let actions = ring::book::compile(&m, &m.board.macros["mix"], false).unwrap();
        assert!(matches!(actions.front(),Some(ring::book::Step::Cue(a)) if a.parallel));
        assert!(matches!(actions.back(), Some(ring::book::Step::Turn(0, None))));
    }
}

#[test]
fn no_implicit_tap_after_leave_lost_focus_or_tab_change() {
    let root = tempfile::tempdir().unwrap();
    let mut p = simulated_panel(&root.path().join("a"));
    for cancel in [Action::Pointer((33, 44)), Action::Cancel, Action::Key(skydive::Key::TAB)] {
        p.action(Action::Pointer((700, 82))).unwrap();
        p.action(Action::Button(true)).unwrap();
        p.action(cancel).unwrap();
        p.action(Action::Button(false)).unwrap();
        assert!(!p.head.active());
    }
    p.draw();
    assert_eq!(p.tab(), Tab::Piano);
    let count = p.pictures;
    p.draw();
    assert!(p.pictures > count, "incoming camera observed even on Piano");
}

#[cfg(feature = "viewer")]
#[test]
fn local_stop_preempts_remote_hold_without_leaking_pointer_state() {
    let root = tempfile::tempdir().unwrap();
    let mut p = simulated_panel(&root.path().join("a"));
    tap(&mut p, 701, 150);
    tap(&mut p, 701, 150);
    p.action(Action::Pointer((700, 82))).unwrap();
    p.action(Action::Button(true)).unwrap();
    assert!(p.head.active());
    for a in [Action::Pointer((688, 181)), Action::Button(true), Action::Button(false)] {
        p.action(Action::Local(Box::new(a))).unwrap();
    }
    p.action(Action::Button(false)).unwrap();
    assert!(!p.head.active());
}

#[test]
fn missing_axis_or_speaker_prevents_the_first_move_of_a_combo() {
    let root = tempfile::tempdir().unwrap();
    let mut p = simulated_panel(&root.path().join("a"));
    p.head.controls[1][0] = false;
    assert!(p.head.start(&p.memory, "left U0.4").is_err());
    assert!(!p.head.active());
    p.head.start(&p.memory, "left,pop").unwrap();
    assert!(p.head.tick(&mut Device::Local, &p.memory).is_err());
    assert!(!p.head.active());
}

#[test]
fn overflow_cancels_instead_of_blocking_the_agent() {
    use skydive::InputSink;
    let (tx, _rx) = mpsc::sync_channel(1);
    let mut input = input::Input(tx, Arc::default());
    input.pointer(0, 0).unwrap();
    assert!(input.button(skydive::Button::Left, false).is_err());
    assert!(input.1.load(std::sync::atomic::Ordering::Acquire));
}

#[test]
fn uncertain_home_keeps_the_session_usable_for_origin_reset() {
    let root = tempfile::tempdir().unwrap();
    let mut p = simulated_panel(&root.path().join("a"));
    p.head.uncertain = true;
    tap(&mut p, 868, 186);
    p.head.tick(&mut p.device, &p.memory).unwrap(); // Dequeue Home.
    let error = p.head.tick(&mut p.device, &p.memory).unwrap_err();
    assert_eq!(error.0.code, portos_jsonrpc::error_codes::INVALID_PARAMS);
    p.head.stop();
    tap(&mut p, 861, 147);
    assert!(!p.head.uncertain);
}

#[test]
fn mute_and_assignment_are_per_device_and_broken_cues_do_not_run() {
    let root = tempfile::tempdir().unwrap();
    let mut p = simulated_panel(&root.path().join("a"));
    tap(&mut p, 912, 490);
    tap(&mut p, 714, 524);
    tap(&mut p, 680, 325);
    let q = simulated_panel(&root.path().join("other"));
    assert_eq!(q.memory.library.muted, [true, false]);
    assert_eq!(q.memory.library.cue(1), "chirp");
    let other = ring::book::Library::open(&q.memory, Some("74f21153-b36d-4600-aa79-e59b463bf16d")).unwrap();
    assert_eq!(other.muted, [false, false]);
    assert_eq!(other.cue(1), "die");
    p.memory.library.cues[1] = Some("nod".into());
    let timing = Timings::open(&p.memory, true).unwrap();
    assert!(!cue(&mut p, &timing, 1).unwrap());
    assert!(!p.head.active());
}

#[test]
fn piano_recording_preserves_independent_key_releases_and_reopens_for_edit() {
    let root = tempfile::tempdir().unwrap();
    let mut p = simulated_panel(&root.path().join("a"));
    tap(&mut p, 359, 602);
    assert_eq!(p.tab(), Tab::Piano);
    tap(&mut p, 187, 510);
    let a = skydive::Key::letter('A').unwrap();
    let b = skydive::Key::letter('S').unwrap();
    for action in [Action::Key(a), Action::Key(b), Action::Key(a), Action::Release(b), Action::Release(a)] {
        p.action(action).unwrap();
    }
    tap(&mut p, 173, 500);
    tap(&mut p, 634, 512);
    assert_eq!(p.tab(), Tab::RingCamera);
    p.action(Action::Text("keys1".into())).unwrap();
    tap(&mut p, 300, 515);
    let line = &p.memory.board.macros["keys1"];
    assert_eq!(line.matches(':').count(), 4, "{line}");
    let audio = ring::book::sound(&p.memory, "keys1", false).unwrap();
    assert!((120..=10000).contains(&audio.ms()));
}

#[test]
fn preview_contains_all_cues_and_offsets_without_dispatch() {
    let root = tempfile::tempdir().unwrap();
    let m = Memory::open(root.path()).unwrap();
    let program = ring::book::compile(&m, "left,pop,chirp", false).unwrap();
    let mix = ring::book::preview(&program);
    let pop = ring::book::pcm("pop").unwrap();
    assert_eq!(&mix[700 * 48..700 * 48 + pop.len()], &pop);
    assert_eq!(&mix[700 * 48 + pop.len()..], &ring::book::pcm("chirp").unwrap());
    let combo = ring::book::compile(&m, "R0.2|@pop|100|100", false).unwrap();
    assert_eq!(&ring::book::preview(&combo)[4800..], &pop);
}

#[test]
fn notes_pages_move_erase_undo_and_delete_survive_reopening() {
    let root = tempfile::tempdir().unwrap();
    let open = || {
        let mut p = Panel::new(Memory::open(root.path()).unwrap(), Device::Local, Tab::Notes);
        p.draw();
        p
    };
    let mut p = open();
    p.action(Action::Text("keep\nerase".into())).unwrap();
    tap(&mut p, 670, 34); // save image
    tap(&mut p, 800, 500);
    gesture(&mut p, (80, 130), Some((550, 220)));
    tap(&mut p, 145, 500);
    gesture(&mut p, (70, 180), Some((310, 220)));
    tap(&mut p, 230, 500);
    tap(&mut p, 190, 200);
    assert_eq!(p.memory.board.notebook.page.lines, Vec::<Vec<Point>>::new());
    tap(&mut p, 60, 116);
    assert_eq!(p.memory.board.notebook.page.text, "keep");
    tap(&mut p, 550, 220);
    assert_eq!(p.memory.board.notebook.page.pins, Vec::<(usize, Point)>::new());
    tap(&mut p, 320, 500);
    tap(&mut p, 321, 549);
    p.action(Action::Text("second".into())).unwrap();
    tap(&mut p, 800, 500);
    tap(&mut p, 400, 500);
    assert_eq!(p.memory.board.notebook.page.text, "second");
    tap(&mut p, 400, 500);
    assert_eq!(p.memory.board.notebook.page.text, "");
    tap(&mut p, 320, 500);
    drop(p);
    let mut p = open();
    assert_eq!(p.memory.board.notebook.page_index, 1);
    assert_eq!(p.memory.board.notebook.page.text, "second");
    tap(&mut p, 45, 548);
    assert_eq!(p.memory.board.notebook.page.pins, [(0, (524, 200))]);
    tap(&mut p, 245, 548);
    for _ in 0..2 {
        tap(&mut p, 456, 548);
    }
    assert_eq!(p.memory.board.notebook.page.text, "keep");
    tap(&mut p, 320, 500);
    assert_eq!(p.memory.board.notebook.page.text, "second");
    for _ in 0..2 {
        tap(&mut p, 456, 548);
    }
    drop(p);
    let mut p = open();
    assert_eq!(p.memory.board.notebook.other_pages.len(), 0);
    assert_eq!(p.memory.board.notebook.page.text, "keep");
    tap(&mut p, 230, 500);
    tap(&mut p, 550, 220);
    let m = open().memory;
    assert_eq!(m.board.notebook.page.pins, Vec::<(usize, Point)>::new());
    assert!(m.dir.join(&m.board.notebook.pictures[0]).is_file());
}

#[test]
fn typing_flows_to_a_new_page_without_overwriting_the_next_one() {
    let root = tempfile::tempdir().unwrap();
    let mut m = Memory::open(root.path()).unwrap();
    m.board.notebook.other_pages.push(droid_apps::notebook::Page { text: "last".into(), ..Default::default() });
    let mut p = Panel::new(m, Device::Local, Tab::Notes);
    p.action(Action::Text(format!("{}end", "x".repeat(73 * 20)))).unwrap();
    let b = Memory::open(root.path()).unwrap().board.notebook;
    assert_eq!((b.page_index, b.page.text.as_str()), (1, "end"));
    assert_eq!(b.other_pages[0].text.lines().count(), 20);
    assert_eq!(b.other_pages[1].text, "last");
}

#[test]
fn remove_mode_confirms_each_name_without_executing_and_can_restore_presets() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("demo");
    let mut p = simulated_panel(&path);
    ring::book::change(&mut p.memory, "custom", Some("up"), true, false).unwrap();
    ring::book::change(&mut p.memory, "shared", Some("right"), true, true).unwrap();
    p.draw();
    tap(&mut p, 673, 225);
    for key in ["custom", "shared", "nod"] {
        tap(&mut p, 710, 292);
        assert!(p.message.contains(key), "{}", p.message);
        assert!(ring::book::visible_names(&p.memory).contains(&key.to_owned()));
        tap(&mut p, 710, 292);
        assert!(!ring::book::visible_names(&p.memory).contains(&key.to_owned()));
        assert!(!p.head.active());
    }
    drop(p);
    let mut p = simulated_panel(&path);
    assert!(p.memory.board.macros.is_empty() && p.memory.library.items.is_empty());
    assert!(p.memory.board.macro_pins.is_empty() && p.memory.library.pinned.is_empty());
    assert_eq!(p.memory.board.hidden_presets, ["nod"]);
    assert!(ring::book::compile(&p.memory, "nod", false).is_ok());
    tap(&mut p, 824, 424);
    assert_eq!(simulated_panel(&path).memory.board.hidden_presets, Vec::<String>::new());
}

#[test]
#[ignore = "physical Ring pan, speaker and estimated return. Requires WIFEDIVE_TEST_RING_ID"]
fn live_hold_release_home_and_piano_route() {
    use clap::Parser;
    let Ok(id) = std::env::var("WIFEDIVE_TEST_RING_ID") else { return };
    let cli =
        crate::Cli::parse_from(["wifedive", "run", "--application", "ring", "--endpoint-id", &id, "--session-id", "live", "--no-agent"]);
    let crate::Command::Run(args) = cli.command else { unreachable!() };
    let root = tempfile::tempdir().unwrap();
    let mut m = Memory::open(&root.path().join("live")).unwrap();
    let mut head = ring::Head::configure(&args, &mut m).unwrap();
    let device = Device::open(Tab::RingCamera, &args, &mut head).unwrap();
    let mut p = Panel::new(m, device, Tab::RingCamera);
    p.head = head;
    let until = Instant::now() + Duration::from_secs(35);
    let advance = |p: &mut Panel| {
        assert!(Instant::now() < until, "camera deadline");
        p.draw();
        p.gesture_tick();
        p.head.tick(&mut p.device, &p.memory).unwrap();
        std::thread::sleep(Duration::from_millis(16));
    };
    while p.pictures < 12 {
        advance(&mut p);
    }
    p.head.started = true;
    tap(&mut p, 700, 152);
    tap(&mut p, 700, 152);
    p.action(Action::Pointer((865, 115))).unwrap();
    p.action(Action::Button(true)).unwrap();
    let started = Instant::now();
    while p.head.holding() && started.elapsed() < Duration::from_millis(3200) {
        advance(&mut p);
    }
    p.action(Action::Button(false)).unwrap();
    while p.head.active() {
        advance(&mut p);
    }
    let pan = p.head.offset[1].abs();
    p.head.start(&p.memory, "home").unwrap();
    while p.head.active() {
        advance(&mut p);
    }
    assert!(p.head.offset[1].abs() <= 2.5);
    assert!(pan > 70.0, "pan was {pan} degrees");
    check_piano_output(&mut p);
}

#[test]
#[ignore = "physical Roborock camera and speaker. Requires WIFEDIVE_TEST_ROBOROCK_ID"]
fn live_stationary_roborock_piano_route() {
    let Ok(id) = std::env::var("WIFEDIVE_TEST_ROBOROCK_ID") else { return };
    let device = device::stationary_robot(&id).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut p = Panel::new(Memory::open(dir.path()).unwrap(), device, Tab::Roborock);
    let deadline = Instant::now() + Duration::from_secs(25);
    while p.pictures < 2 {
        assert!(Instant::now() < deadline, "no live Roborock video");
        p.draw();
        std::thread::sleep(Duration::from_millis(16));
    }
    p.head.started = true;
    check_piano_output(&mut p);
    let Device::Robot(r) = &p.device else { unreachable!() };
    assert!(!r.robot.halt_owed());
}

fn check_piano_output(p: &mut Panel) {
    tap(p, 359, 605);
    assert_eq!(p.tab(), Tab::Piano);
    assert_eq!(p.piano_route(), 1);
    let before = p.device.camera().unwrap().rtc().outgoing_audio();
    tap(p, 78, 400);
    let deadline = Instant::now() + Duration::from_secs(5);
    while p.head.active() {
        assert!(Instant::now() < deadline, "camera audio did not drain");
        p.head.tick(&mut p.device, &p.memory).unwrap();
        std::thread::sleep(Duration::from_millis(16));
    }
    let written = p.device.camera().unwrap().rtc().outgoing_audio() - before;
    eprintln!("Piano key wrote {written} packets");
    assert!(written >= 12);
    tap(p, 200, 94);
    assert_eq!(p.piano_route(), 0);
}

#[test]
fn ring_arrow_taps_step_and_sustained_keys_wait_for_matching_release() {
    use skydive::Key;
    let root = tempfile::tempdir().unwrap();
    let mut p = simulated_panel(&root.path().join("a"));
    p.action(Action::Key(Key::ARROW_LEFT)).unwrap();
    p.action(Action::Release(Key::ARROW_LEFT)).unwrap();
    p.head.tick(&mut p.device, &p.memory).unwrap();
    assert_eq!(p.head.offset, [0., 15.]);
    p.action(Action::Key(Key::ARROW_RIGHT)).unwrap();
    p.elapse_press(Duration::from_millis(180));
    p.gesture_tick();
    assert!(p.head.holding());
    p.head.tick(&mut p.device, &p.memory).unwrap();
    assert_eq!(p.head.offset, [0., -53.]);
    for input in [Action::Button(false), Action::Key(Key::ARROW_RIGHT), Action::Release(Key::ARROW_LEFT)] {
        p.action(input).unwrap();
        assert!(p.head.holding());
    }
    p.action(Action::Release(Key::ARROW_RIGHT)).unwrap();
    assert!(!p.head.active());
}

#[test]
fn ring_sweep_stop_and_recovery_never_repeat_an_unconfirmed_move() {
    let root = tempfile::tempdir().unwrap();
    let mut p = simulated_panel(&root.path().join("a"));
    tap(&mut p, 65, 491);
    p.head.tick(&mut p.device, &p.memory).unwrap();
    assert_eq!(p.head.offset, [0., 68.]);
    tap(&mut p, 690, 181);
    assert!(!p.head.active());
    p.recover_controller(&device::failure(skydive_roborock::RobotError::OutcomeUnknown("unconfirmed".into())));
    assert!(p.head.blocked);
    tap(&mut p, 243, 490);
    assert!(!p.head.active());
    tap(&mut p, 856, 152);
    assert!(!p.head.blocked);
    tap(&mut p, 243, 490);
    p.head.tick(&mut p.device, &p.memory).unwrap();
    assert_eq!(p.head.offset, [0., -68.]);
    p.recover_controller(&Failure::failed("Camera speaker interrupted"));
    assert!(!p.head.active() && !p.head.blocked);
}

#[test]
fn one_shot_voice_and_trace_preserve_pcm_and_motion_without_typed_text() {
    let root = tempfile::tempdir().unwrap();
    let mut p = simulated_panel(&root.path().join("a"));
    let dir = p.memory.dir.clone();
    let marker = dir.join(voice::NEXT);
    std::fs::write(&marker, []).unwrap();
    let t = Timings::open(&p.memory, true).unwrap();
    p.head.trace = t.clone();
    let (audio, path) = voice::Voice::open(&dir, &t, true).unwrap();
    p.memory.voice = Some(audio);
    assert!(marker.exists());
    let now = Instant::now();
    let pcm = vec![-431_i16; 48_000];
    let (tx, rx) = mpsc::channel();
    tx.send(skydive_rtc::AudioChunk { pcm: pcm.clone(), received: now }).unwrap();
    let mut stats = AudioStats::default();
    drain_audio(&rx, None, &mut p.memory, &mut stats).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), skydive_roborock::portos::wav(&pcm));
    assert_eq!(stats.peak, 431);
    assert!(!marker.exists());
    let (tx, rx) = mpsc::channel();
    tx.send(Action::Text("secret-text".into())).unwrap();
    apply_actions(&mut p, &rx, &t).unwrap();
    tap(&mut p, 65, 491);
    p.head.tick(&mut p.device, &p.memory).unwrap();
    t.error("controller", &Failure::failed("Ring video stale. Motion cancelled"));
    p.memory.voice = None;
    let events = std::fs::read_to_string(dir.join("timings.jsonl")).unwrap();
    assert!(!events.contains("secret-text"));
    let events: Vec<Value> = events.lines().map(|s| serde_json::from_str(s).unwrap()).collect();
    assert!(events.iter().any(|v| v["sample_offset"] == 0 && v["received_ms"].is_number()));
    assert!(events.iter().any(|v| v["input"] == "text" && v["source"] == "agent"));
    assert!(events.iter().any(|v| v["ptz"] == "request" && v["duration_ms"] == 2000));
    assert!(events.iter().any(|v| v["category"] == "stale_video"));
    assert!(events.iter().any(|v| v["voice"] == "end" && v["samples"] == 48000));
}

#[test]
fn expressive_presets_resolve_to_distinct_samples_and_keep_the_alarm_separate() {
    let root = tempfile::tempdir().unwrap();
    let p = simulated_panel(&root.path().join("a"));
    let saved = |name| ring::book::sound(&p.memory, name, false).unwrap().samples;
    for name in ["happy", "sad", "curious"] {
        let samples = saved(name);
        assert_eq!(samples, ring::book::pcm(&format!("pet {name}")).unwrap());
        assert_ne!(samples, saved("alarm"));
        assert!(samples.iter().any(|s| s.unsigned_abs() > 1024));
    }
    assert_ne!(saved("happy"), saved("sad"));
    assert!(ring::book::validate_cue(&p.memory, "happy").is_ok());
}

#[test]
fn happy_button_uses_the_speaker_without_cancelling_a_pending_sweep() {
    let root = tempfile::tempdir().unwrap();
    let mut p = simulated_panel(&root.path().join("a"));
    tap(&mut p, 65, 491);
    tap(&mut p, 714, 324);
    assert!(p.head.speaker.busy());
    assert_eq!(p.message, "Playing happy");
    p.head.tick(&mut p.device, &p.memory).unwrap();
    assert_eq!(p.head.offset, [0., 68.]);
    tap(&mut p, 690, 181);
    assert!(!p.head.active());
}

#[test]
fn a_blank_surface_cannot_start_ring_agent_control() {
    assert!(!camera_ready(&Device::Local));
    assert!(camera_ready(&Device::TestHead(ring::Scene::new())));
}
