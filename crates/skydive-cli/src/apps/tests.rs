#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;
use droid_apps::me::Profile;
use droid_sound::Tape;
use portos_cloud::controller::ControllerError;
use portos_testkit::skydive::{FakeSkydive, Script};
use serde_json::Value;
use skydive_roborock::portos::Messenger;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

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
    let mut p = Panel::new(Memory::open(root.path()).unwrap(), Device::Local, Tab::Midi);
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
    let args = |more: &[&str]| run_args(&[&["--application", "midi", "--new"], more].concat());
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

/// Clicks a button of the MIDI tab, by its name.
#[track_caller]
fn midi(p: &mut Panel, name: &str) {
    let at = p.midi_button(name);
    assert!(at.is_some(), "no button {name:?}");
    click(p, at.unwrap());
}

/// Lets time pass on the speaker of a camera that a test holds.
fn pass(p: &mut Panel, camera: &Tape, ms: u64) {
    for _ in 0..ms / 20 {
        p.midi_tick();
        camera.turn();
    }
}

/// Whether anything sounds on it in the next `ms`.
fn sounds(p: &mut Panel, camera: &Tape, ms: u64) -> bool {
    let from = camera.heard().len();
    pass(p, camera, ms);
    camera.heard()[from..].iter().any(|s| s.unsigned_abs() > 100)
}

/// A panel on its MIDI tab, with a camera that a tape stands in for.
fn beside_a_camera(root: &Path) -> (Panel, Arc<Tape>) {
    let mut p = Panel::new(Memory::open(root).unwrap(), Device::Local, Tab::Midi);
    let camera = Arc::new(Tape::default());
    p.use_camera(Arc::clone(&camera) as _);
    (p, camera)
}

#[test]
fn keys_on_this_computer_sound_once_each_until_they_are_let_go() {
    let root = tempfile::tempdir().unwrap();
    let mut p = Panel::new(Memory::open(root.path()).unwrap(), Device::Local, Tab::Midi);
    midi(&mut p, "C#4");
    let a = skydive::Key::letter('A').unwrap();
    for action in [Action::Key(a), Action::Key(a), Action::Release(a), Action::Text("a".into())] {
        p.action(action).unwrap();
    }
    let wave = |n: usize| std::fs::read(root.path().join(format!("memories/midi-{n}.wav")));
    let (sharp, held, typed) = (wave(0).unwrap(), wave(1).unwrap(), wave(2).unwrap());
    assert!(sharp.starts_with(b"RIFF") && held.len() == sharp.len());
    assert_ne!(sharp, held);
    assert!(held.len() > 4000 * 48 * 2 && typed.len() < 1000 * 48 * 2, "a key is held for 4 s at most, a typed one is short");
    assert!(wave(3).is_err(), "a key that is down does not begin again");

    // A beat goes out whole, and once.
    midi(&mut p, "1 Kick");
    midi(&mut p, "step 1");
    midi(&mut p, "step 9");
    midi(&mut p, "PLAY");
    let beat = wave(4).unwrap().len() / 96;
    assert!((8000..=10_000).contains(&beat), "{beat} ms");
    for control in [(815, 170), (815, 225)] {
        click(&mut p, control);
        assert_eq!((p.output(), p.message.as_str()), (0, "open a live Ring or Roborock session first"));
    }
}

#[test]
fn a_beat_plays_on_the_camera_until_it_is_ended() {
    type End = fn(&mut Panel);
    let root = tempfile::tempdir().unwrap();
    let (mut p, camera) = beside_a_camera(root.path());
    assert_eq!(p.output(), 1, "a camera that takes sound is where the music goes");
    midi(&mut p, "1 Kick");
    midi(&mut p, "step 1");
    midi(&mut p, "PLAY");
    assert!(sounds(&mut p, &camera, 2400) && sounds(&mut p, &camera, 2400) && sounds(&mut p, &camera, 9600), "bar after bar");
    midi(&mut p, "PLAY");
    pass(&mut p, &camera, 200);
    assert!(!sounds(&mut p, &camera, 3000));

    let endings: [(End, &str); 5] = [
        (|p| click(p, (815, 290)), "STOP"),
        (|p| p.action(Action::Cancel).unwrap(), "the input was interrupted"),
        (|p| p.recover_controller(&Failure::failed("Camera speaker interrupted")), "STOP"),
        (|p| click(p, (815, 120)), "the output changed"),
        (|p| p.action(Action::Key(skydive::Key::TAB)).unwrap(), "another tab was opened"),
    ];
    for (end, why) in endings {
        click(&mut p, (815, 170));
        midi(&mut p, "PLAY");
        assert!(sounds(&mut p, &camera, 2400), "{why}");
        end(&mut p);
        assert_eq!(p.midi_ended(), Some(format!("Pattern A ended: {why}").as_str()));
        pass(&mut p, &camera, 200);
        assert!(!sounds(&mut p, &camera, 3000), "{why}");
    }
    assert_eq!(p.tab(), Tab::Clicker);
}

#[test]
fn a_beat_that_nobody_minds_ends_after_five_minutes() {
    let root = tempfile::tempdir().unwrap();
    let (mut p, camera) = beside_a_camera(root.path());
    midi(&mut p, "1 Kick");
    midi(&mut p, "step 1");
    midi(&mut p, "PLAY");
    pass(&mut p, &camera, 200_000);
    click(&mut p, (690, 34)); // Save image
    pass(&mut p, &camera, 200_000);
    assert_eq!(p.midi_ended(), None);
    pass(&mut p, &camera, 110_000);
    assert!(p.midi_ended().unwrap().starts_with("Pattern A ended: "));
}

#[test]
fn keys_and_pads_sound_on_both_and_end_when_they_are_let_go() {
    let root = tempfile::tempdir().unwrap();
    let (mut p, camera) = beside_a_camera(root.path());
    let a = skydive::Key::letter('A').unwrap();
    let wave = root.path().join("memories/midi-0.wav");
    for (output, at) in [(1, 170), (2, 225)] {
        click(&mut p, (815, at));
        assert_eq!((p.output(), wave.exists()), (output, false));
        p.action(Action::Key(a)).unwrap();
        assert!(sounds(&mut p, &camera, 1000) && sounds(&mut p, &camera, 1000));
        p.action(Action::Release(a)).unwrap();
        pass(&mut p, &camera, 200);
        assert!(!sounds(&mut p, &camera, 1000));
    }
    assert!(wave.exists());

    // Only a speaker that mixes repeats a pad.
    click(&mut p, (815, 170));
    midi(&mut p, "HOLD");
    midi(&mut p, "1 Kick");
    assert!(sounds(&mut p, &camera, 600) && sounds(&mut p, &camera, 600) && sounds(&mut p, &camera, 600));
    midi(&mut p, "1 Kick");
    pass(&mut p, &camera, 200);
    assert!(!sounds(&mut p, &camera, 1000));
}

#[test]
fn a_pad_that_repeats_is_recorded_as_often_as_the_camera_sounded_it() {
    let endings: [fn(&mut Panel); 4] = [
        |p| midi(p, "3 Hat"),
        |p| click(p, (815, 290)), // Stop audio
        |p| click(p, (815, 120)), // Local
        |p| p.action(Action::Key(skydive::Key::TAB)).unwrap(),
    ];
    for end in endings {
        for ms in (600..=800).step_by(20) {
            let root = tempfile::tempdir().unwrap();
            let (mut p, camera) = beside_a_camera(root.path());
            for button in ["3 Hat", "RATE -", "RATE -", "REC", "HOLD", "PLAY", "3 Hat"] {
                midi(&mut p, button);
            }
            pass(&mut p, &camera, ms);
            end(&mut p);
            drop(p);
            // The first comes 100 ms after the click, the next each 150 ms, and 80 ms are on their way to the speaker.
            let sounded = (ms + 80 - 100).div_ceil(150);
            let kept = std::fs::read_to_string(root.path().join("memories/midi.json")).unwrap();
            assert_eq!(kept.matches("\"step\":").count() as u64, sounded, "{ms} ms");
        }
    }
}

#[test]
fn pads_play_the_sounds_of_the_panel_and_old_tunes_and_move_nothing() {
    let root = tempfile::tempdir().unwrap();
    let mut m = Memory::open(root.path()).unwrap();
    m.board.macros.insert("ditty".into(), "|keys 0:C4:250 600:E4:500|300|50".into());
    m.board.macros.insert("wink".into(), "R0.2 L0.2|pop".into());
    m.save().unwrap();
    let mut p = Panel::new(m, Device::Local, Tab::Midi);
    let camera = Arc::new(Tape::default());
    p.use_camera(Arc::clone(&camera) as _);
    assert!(p.midi_button("SING").is_none(), "this panel has no voice");
    midi(&mut p, "5 ~nod");
    assert_eq!(p.message, "~nod moves nothing: the pads of this panel only play sounds");
    assert!(!sounds(&mut p, &camera, 500));
    for name in ["7 \u{266a}happy", "8 \u{266a}twinkle"] {
        midi(&mut p, name);
        assert!(sounds(&mut p, &camera, 500), "{name}");
        pass(&mut p, &camera, 5000);
    }

    midi(&mut p, "1 Kick");
    let mut seen = vec![];
    while p.midi_button("1 \u{266a}ditty").is_none() {
        assert!(seen.len() < 60, "no old tune among the sounds");
        midi(&mut p, "SOUND +");
        seen.push(());
    }
    let wink = p.midi_button("1 ~wink").or(p.midi_button("1 \u{266a}wink"));
    assert_eq!(wink, None, "what also moves is for the Ring tab");
    pass(&mut p, &camera, 5000);
    midi(&mut p, "1 \u{266a}ditty");
    assert!(!sounds(&mut p, &camera, 280), "its delay");
    assert!(sounds(&mut p, &camera, 400));
    pass(&mut p, &camera, 200);
    assert!(sounds(&mut p, &camera, 300), "its second key");
}

#[test]
fn a_sound_macro_is_made_when_it_is_needed_and_kept_until_it_is_changed() {
    let root = tempfile::tempdir().unwrap();
    let mut m = Memory::open(root.path()).unwrap();
    for i in 0..20 {
        m.board.macros.insert(format!("a{i:02}"), format!("|keys {i}:C4:250"));
    }
    m.board.hidden_presets = ring::book::names(&m).into_iter().filter(|name| !m.board.macros.contains_key(name)).collect();
    let mut p = Panel::new(m, Device::Local, Tab::Notes);
    let camera = Arc::new(Tape::default());
    p.use_camera(Arc::clone(&camera) as _);
    let tab = (130, 605);
    click(&mut p, tab);
    assert_eq!((p.tab(), p.midi_sounds()), (Tab::Midi, (20, 0)), "opening it makes none");
    midi(&mut p, "1 Kick");
    while p.midi_button("1 \u{266a}a00").is_none() {
        midi(&mut p, "SOUND +");
    }
    pass(&mut p, &camera, 1000);
    assert_eq!(p.midi_sounds(), (20, 0), "nor does going through them");
    midi(&mut p, "1 \u{266a}a00");
    assert!(sounds(&mut p, &camera, 500));
    assert_eq!(p.midi_sounds(), (20, 1));

    // It is still there when the tab is opened again. One that is written differently is made anew, for its pad and
    // beside the panel.
    click(&mut p, (590, 605));
    click(&mut p, tab);
    assert_eq!(p.midi_sounds(), (20, 1));
    click(&mut p, (590, 605));
    p.memory.board.macros.insert("a00".into(), "|keys 0:G4:250".into());
    click(&mut p, tab);
    let deadline = Instant::now() + Duration::from_secs(30);
    while p.midi_sounds() != (20, 1) {
        assert!(Instant::now() < deadline, "the sound of the pad is not made: {:?}", p.midi_sounds());
        std::thread::sleep(Duration::from_millis(1)); // a poll interval inside a deadline loop
    }
}

/// The speaker of a camera whose line can refuse a frame, as a full queue does, or go down.
#[derive(Default)]
struct Shaky {
    sent: AtomicU64,
    refuses: AtomicBool,
    down: AtomicBool,
}

impl skydive_roborock::robot::Line for Shaky {
    fn connected(&self) -> bool {
        !self.down.load(Ordering::SeqCst)
    }
    fn send(&self, _: &[i16; 960]) -> bool {
        let takes = !self.refuses.swap(false, Ordering::SeqCst);
        self.sent.fetch_add(u64::from(takes), Ordering::SeqCst);
        takes
    }
    fn sent(&self) -> u64 {
        self.sent.load(Ordering::SeqCst)
    }
}

impl skydive_roborock::Speaker for Shaky {
    fn play(&self, _: &[i16]) -> Result<(), skydive_roborock::RobotError> {
        Err(skydive_roborock::RobotError::SoundBusy)
    }
    fn line(&self) -> Option<&dyn skydive_roborock::robot::Line> {
        Some(self)
    }
}

/// A panel on its MIDI tab whose controller and music share the mixer of such a camera.
fn beside_a_shaky_camera(root: &Path) -> (Panel, Arc<Shaky>) {
    let mut p = Panel::new(Memory::open(root).unwrap(), Device::TestHead(ring::Scene::new()), Tab::Midi);
    let camera = Arc::new(Shaky::default());
    p.use_camera(Arc::new(p.head.speaker.desk_on(Arc::clone(&camera) as _)));
    (p, camera)
}

/// Turns as the run does, until `done`.
#[track_caller]
fn turns(p: &mut Panel, what: &str, done: impl Fn(&Panel) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done(p) {
        assert!(Instant::now() < deadline, "{what}");
        if let Err(e) = p.turn(true) {
            p.recover_controller(&e);
        }
        std::thread::sleep(crate::DRAW_EVERY);
    }
}

#[test]
fn a_frame_that_the_camera_refuses_ends_the_music_whenever_that_is() {
    let root = tempfile::tempdir().unwrap();
    let (mut p, camera) = beside_a_shaky_camera(root.path());
    midi(&mut p, "1 Kick");
    for step in 1..=16 {
        midi(&mut p, &format!("step {step}"));
    }
    for _ in 0..16 {
        midi(&mut p, "TEMPO +");
    }
    // A step takes 75 ms and a turn 16: each time it is another moment between two of them.
    for after in 0..40 {
        p.message.clear();
        midi(&mut p, "PLAY");
        let from = camera.sent.load(Ordering::SeqCst);
        turns(&mut p, "it does not play", |_| camera.sent.load(Ordering::SeqCst) > from + 5 + after % 8);
        assert_eq!(p.midi_ended(), None);
        std::thread::sleep(Duration::from_millis(after % 16)); // the moment, not a wait for anything
        camera.refuses.store(true, Ordering::SeqCst);
        turns(&mut p, "the music goes on", |p| p.midi_ended().is_some());
        assert_eq!(p.message, "Stopped: Camera speaker interrupted", "run {after}");
    }
}

#[test]
fn the_start_sound_is_over_in_time_also_while_a_dense_beat_plays() {
    let root = tempfile::tempdir().unwrap();
    let (mut p, _) = beside_a_shaky_camera(root.path());
    midi(&mut p, "1 Kick");
    for step in 1..=16 {
        midi(&mut p, &format!("step {step}"));
    }
    let start = ring::book::sound(&p.memory, "pop", false).unwrap();
    p.head.speaker.play(&p.device, &p.memory, start).unwrap();
    assert!(p.head.speaker.announces());
    midi(&mut p, "PLAY");
    turns(&mut p, "it is never over", |p| !p.head.speaker.announces());
    assert!(p.head.speaker.busy() && p.midi_ended().is_none(), "the beat goes on");
}

#[test]
fn this_computer_plays_nothing_that_the_camera_refuses() {
    let root = tempfile::tempdir().unwrap();
    let (mut p, camera) = beside_a_shaky_camera(root.path());
    click(&mut p, (815, 225));
    assert_eq!(p.output(), 2);
    camera.down.store(true, Ordering::SeqCst);
    midi(&mut p, "1 Kick");
    midi(&mut p, "C4");
    assert!(!root.path().join("memories/midi-0.wav").exists());
}

#[test]
fn a_melody_is_there_in_the_next_run_and_a_damaged_file_is_set_aside() {
    let root = tempfile::tempdir().unwrap();
    let (mut p, camera) = beside_a_camera(root.path());
    midi(&mut p, "REC");
    for letter in ['A', 'S'] {
        let key = skydive::Key::letter(letter).unwrap();
        p.action(Action::Key(key)).unwrap();
        p.action(Action::Release(key)).unwrap();
    }
    pass(&mut p, &camera, 1000);
    drop(p);
    let (mut p, camera) = beside_a_camera(root.path());
    midi(&mut p, "PLAY");
    assert!(sounds(&mut p, &camera, 1000));
    drop(p);

    let file = root.path().join("memories/midi.json");
    let kept = std::fs::read_to_string(&file).unwrap();
    assert_eq!(kept.matches("\"note\"").count(), 2, "{kept}");
    let newer = kept.replace("\"version\":1", "\"version\":2");
    std::fs::write(&file, &newer).unwrap();
    let (mut p, _) = beside_a_camera(root.path());
    assert!(p.message.contains("cannot be read: a newer version wrote it"), "{}", p.message);
    midi(&mut p, "step 1");
    drop(p);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), newer, "it is left alone");

    std::fs::write(&file, "{").unwrap();
    let (mut p, _) = beside_a_camera(root.path());
    assert!(p.message.starts_with("The pads and patterns were damaged. They are in midi-damaged-"), "{}", p.message);
    midi(&mut p, "step 1");
    drop(p);
    assert!(std::fs::read_to_string(&file).unwrap().contains("\"step\":1"));
    let aside = std::fs::read_dir(root.path().join("memories")).unwrap().flatten();
    assert_eq!(aside.filter(|f| f.file_name().to_string_lossy().starts_with("midi-damaged-")).count(), 1);
}

#[test]
fn the_midi_tab_fits_beside_its_outputs_and_opens_by_its_old_name() {
    for name in ["midi", "piano"] {
        assert_eq!(run_args(&["--application", name, "--new"]).application, Some(Tab::Midi));
    }
    let root = tempfile::tempdir().unwrap();
    let (mut p, camera) = beside_a_camera(root.path());
    midi(&mut p, "1 Kick");
    for step in [1, 5, 9, 13] {
        midi(&mut p, &format!("step {step}"));
    }
    midi(&mut p, "PLAY");
    pass(&mut p, &camera, 700);
    p.draw();
    p.no_overlapping_buttons();
    if let Ok(path) = std::env::var("WIFEDIVE_MIDI_PICTURE") {
        droid_apps::files::write_png(Path::new(&path), &p.pixels, (W, H)).unwrap();
    }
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
    assert_eq!(p.tab(), Tab::Midi);
    let count = p.pictures;
    p.draw();
    assert!(p.pictures > count, "incoming camera observed even on MIDI");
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
fn live_hold_release_home_and_midi_output() {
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
    check_midi_output(&mut p);
}

#[test]
#[ignore = "physical Roborock camera and speaker. Requires WIFEDIVE_TEST_ROBOROCK_ID"]
fn live_stationary_roborock_midi_output() {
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
    check_midi_output(&mut p);
    let Device::Robot(r) = &p.device else { unreachable!() };
    assert!(!r.robot.halt_owed());
}

fn check_midi_output(p: &mut Panel) {
    tap(p, 359, 605);
    assert_eq!(p.tab(), Tab::Midi);
    p.midi_tick();
    assert_eq!(p.output(), 1);
    let before = p.device.camera().unwrap().rtc().outgoing_audio();
    midi(p, "C4");
    let deadline = Instant::now() + Duration::from_secs(5);
    while p.head.active() {
        assert!(Instant::now() < deadline, "camera audio did not drain");
        p.head.tick(&mut p.device, &p.memory).unwrap();
        std::thread::sleep(Duration::from_millis(16));
    }
    let written = p.device.camera().unwrap().rtc().outgoing_audio() - before;
    eprintln!("MIDI key wrote {written} packets");
    assert!(written >= 12);
    tap(p, 815, 120);
    assert_eq!(p.output(), 0);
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
