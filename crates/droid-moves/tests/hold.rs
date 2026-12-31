//! Steps of a pan-tilt camera that ignores one sent while it still turns, and macros held on it and on a
//! vacuum, on a clock that moves only as far as the test lets it.
#![allow(clippy::unwrap_used, clippy::panic, clippy::disallowed_methods)]

use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use droid_devices::moves::Motion;
use droid_devices::{BatchLimits, Direction, MoveCmd, Moved, Robot, RobotError};
use droid_moves::controls::{Clock, Controls, HoldNews};
use droid_moves::line::{Item, compile_token};
use skydive_sim::Bounds;

const DEADLINE: Duration = Duration::from_secs(20);
const EVERY: Duration = Duration::from_secs(2);

/// Jumps to the end of each wait of the controls, but never past `limit`.
#[derive(Default)]
struct TestClock {
    /// Now, and the limit.
    time: Mutex<(Duration, Duration)>,
}

impl Clock for TestClock {
    fn now(&self) -> Duration {
        self.time.lock().unwrap().0
    }
    fn block_for(&self, d: Duration) -> Duration {
        let mut time = self.time.lock().unwrap();
        if time.0 >= time.1 {
            return Duration::from_millis(1);
        }
        time.0 = time.1.min(time.0 + d);
        Duration::ZERO
    }
}

impl TestClock {
    fn advance(&self, d: Duration) {
        self.time.lock().unwrap().0 += d;
    }
}

/// A Ring as measured, or a vacuum that takes batches. A camera answers each step after 0.2 s and turns for
/// 0.9 s; a step that comes meanwhile is answered as done, and lost.
struct Device {
    clock: Arc<TestClock>,
    camera: bool,
    /// When each command came, in milliseconds.
    sent: Mutex<Vec<u128>>,
    head: Mutex<Head>,
    /// How long the next command takes to reach the camera.
    late: Mutex<Duration>,
    /// Holds the next larger turn after its first step, until the test lets it go on.
    halfway: Mutex<Option<Receiver<()>>>,
    /// The n-th command (1-based) has this answer.
    fails: Option<(usize, RobotError)>,
}

#[derive(Default)]
struct Head {
    /// Steps left and up of where it began, and the highest it can go.
    pan: i32,
    tilt: i32,
    top: Option<i32>,
    turning_until: Duration,
}

impl Device {
    fn answer(&self) -> Result<(), RobotError> {
        let n = {
            let mut sent = self.sent.lock().unwrap();
            sent.push(self.clock.now().as_millis());
            sent.len()
        };
        match &self.fails {
            Some((at, e)) if *at == n => Err(e.clone()),
            _ => Ok(()),
        }
    }

    /// Makes the steps of one command as Port OS sends them, and says how many the camera counts.
    fn steps(&self, degrees: f64, axis: impl Fn(&mut Head) -> &mut i32) -> Result<f64, RobotError> {
        self.answer()?;
        self.clock.advance(std::mem::take(&mut *self.late.lock().unwrap()));
        #[allow(clippy::cast_possible_truncation)]
        let count = (degrees.abs() / 15.4).round().max(1.0) as i32;
        let mut counted = 0.0;
        for step in 0..count {
            if step > 0 {
                if let Some(go_on) = self.halfway.lock().unwrap().take() {
                    go_on.recv_timeout(DEADLINE).unwrap();
                }
                self.clock.advance(Duration::from_millis(700));
            }
            let now = self.clock.now();
            let mut head = self.head.lock().unwrap();
            if head.top == Some(head.tilt) && degrees > 0.0 {
                break;
            }
            if now >= head.turning_until {
                *axis(&mut head) += if degrees > 0.0 { 1 } else { -1 };
                head.turning_until = now + Duration::from_millis(900);
            }
            counted += 15.0 * degrees.signum();
            self.clock.advance(Duration::from_millis(200));
        }
        Ok(counted)
    }
}

impl Robot for Device {
    fn bounds(&self) -> Bounds {
        Bounds {
            min_velocity: -0.3,
            max_velocity: 0.3,
            min_omega: -0.8,
            max_omega: 0.8,
            min_duration_ms: 500,
            max_duration_ms: 5000,
            duration_increment_ms: 500,
        }
    }
    fn start_session(&self) -> Result<(), RobotError> {
        Ok(())
    }
    fn move_and_wait(&self, seq: u64, m: MoveCmd) -> Result<Moved, RobotError> {
        let degrees = (m.omega * f64::from(m.duration_ms) / 1000.0).to_degrees();
        let turned_deg = self.steps(degrees, |head| &mut head.pan)?;
        Ok(Moved { seq, distance_m: 0.0, turned_deg, tilted_deg: 0.0, pose: None })
    }
    fn send_move(&self, _seq: u64, _m: MoveCmd) -> Result<(), RobotError> {
        self.answer()
    }
    fn tilt(&self, seq: u64, degrees: f64) -> Result<Moved, RobotError> {
        let tilted_deg = self.steps(degrees, |head| &mut head.tilt)?;
        Ok(Moved { seq, distance_m: 0.0, turned_deg: 0.0, tilted_deg, pose: None })
    }
    fn pan_tilts(&self) -> bool {
        self.camera
    }
    fn batch_limits(&self) -> Option<BatchLimits> {
        (!self.camera).then_some(BatchLimits { max_moves: 50, max_ms: 15_000 })
    }
    /// Answers when it has run, a second late.
    fn send_batch(&self, _seq: u64, moves: &[MoveCmd]) -> Result<(), RobotError> {
        self.answer()?;
        let ms: u32 = moves.iter().map(|m| m.duration_ms).sum();
        let done = self.clock.now() + Duration::from_millis(u64::from(ms) + 1000);
        let deadline = Instant::now() + DEADLINE;
        while self.clock.now() < done && Instant::now() < deadline {
            // Nothing else may be waiting for a time.
            self.clock.block_for(Duration::from_millis(1));
            std::thread::yield_now();
        }
        Ok(())
    }
    fn stop(&self) -> Result<(), RobotError> {
        Ok(())
    }
    fn go_home(&self) -> Result<(), RobotError> {
        Ok(())
    }
    fn end_session(&self) -> Result<(), RobotError> {
        Ok(())
    }
}

struct Rig {
    controls: Controls,
    device: Arc<Device>,
    clock: Arc<TestClock>,
    news: Arc<Mutex<Vec<HoldNews>>>,
}

fn rig_of(camera: bool, top: Option<i32>, fails: Option<(usize, RobotError)>) -> Rig {
    let clock = Arc::new(TestClock::default());
    let head = Mutex::new(Head { top, ..Head::default() });
    let device = Arc::new(Device {
        clock: Arc::clone(&clock),
        camera,
        sent: Mutex::default(),
        head,
        late: Mutex::default(),
        halfway: Mutex::default(),
        fails,
    });
    let controls = Controls::start_with_clock(Arc::clone(&device) as Arc<dyn Robot>, Arc::clone(&clock) as Arc<dyn Clock>);
    let news: Arc<Mutex<Vec<HoldNews>>> = Arc::default();
    let told = Arc::clone(&news);
    controls.on_hold(move |n| told.lock().unwrap().push(n));
    Rig { controls, device, clock, news }
}

fn camera() -> Rig {
    rig_of(true, None, None)
}

impl Rig {
    fn items(&self, line: &str) -> Vec<Item> {
        line.split_whitespace().flat_map(|token| compile_token(token, &self.controls.limits()).unwrap()).collect()
    }

    fn hold(&self, name: &str, line: &str) {
        self.controls.hold(name, self.items(line), EVERY).unwrap();
    }

    /// Lets the clock run to `ms`.
    fn run_to(&self, ms: u64) {
        let to = Duration::from_millis(ms);
        self.clock.time.lock().unwrap().1 = to;
        self.until("the clock", |rig| {
            let status = rig.controls.status();
            if status.running.is_none() && status.queued_ms == 0 && status.holding.is_none() {
                // Nothing waits, so nothing moves the clock.
                let mut time = rig.clock.time.lock().unwrap();
                time.0 = time.0.max(to);
            }
            rig.clock.now() >= to
        });
    }

    fn until(&self, what: &str, f: impl Fn(&Rig) -> bool) {
        let deadline = Instant::now() + DEADLINE;
        while !f(self) {
            assert!(Instant::now() < deadline, "timed out waiting for {what}: {:?} {:?}", self.sent(), self.controls.status());
            std::thread::yield_now();
        }
    }

    fn ended(&self, how: &str) {
        self.until(how, |rig| rig.controls.status().hold_ended.as_deref() == Some(how));
        assert_eq!(self.controls.status().holding, None);
    }

    fn sent(&self) -> Vec<u128> {
        self.device.sent.lock().unwrap().clone()
    }

    /// Steps left and up of where the camera began.
    fn head(&self) -> (i32, i32) {
        let head = self.device.head.lock().unwrap();
        (head.pan, head.tilt)
    }
}

#[test]
fn a_camera_is_back_where_it_began_after_five_nods_however_they_are_asked_for() {
    let nods = "U20 D20 ".repeat(5);
    for ask in ["line", "macro"] {
        let rig = camera();
        match ask {
            "line" => rig.controls.run_line(&nods).unwrap(),
            _ => rig.controls.run_macro(rig.items(&nods)).unwrap(),
        }
        rig.run_to(4500);
        assert_eq!(rig.head(), (0, 1), "{ask}: up for the third time");
        rig.run_to(20_000);
        assert_eq!(rig.sent(), (0..10).map(|n| n * 1000).collect::<Vec<_>>(), "{ask}: a step a second");
        assert_eq!((rig.head(), rig.controls.status().last_done), ((0, 0), Some(10)), "{ask}");
    }
}

#[test]
fn turns_buttons_and_larger_moves_wait_for_the_camera_too() {
    let rig = camera();
    // One step, three, one, and then two up.
    rig.controls.run_line("L15 R45 L30 U30").unwrap();
    rig.run_to(20_000);
    assert_eq!(rig.sent(), [0, 1000, 3800, 5700]);
    assert_eq!(rig.head(), (0, 2));
    // The step sent last is not over when the button is clicked.
    rig.controls.run_line("U20").unwrap();
    rig.until("the tilt", |rig| rig.sent().len() == 5);
    rig.controls.click(Motion::TurnLeft);
    rig.clock.time.lock().unwrap().1 = Duration::from_secs(40);
    rig.until("a turn of 30 degrees", |rig| rig.head() == (2, 3));
    assert_eq!(rig.sent()[5] - rig.sent()[4], 1000);
}

#[test]
fn stop_ends_a_line_while_it_waits_for_the_camera() {
    let rig = camera();
    rig.controls.run_line("U20 D20 U20").unwrap();
    rig.run_to(500);
    rig.controls.stop();
    assert_eq!((rig.controls.status().queued_ms, rig.controls.status().running), (0, None));
    rig.controls.run_line("D20").unwrap();
    rig.run_to(10_000);
    assert_eq!(rig.sent(), [0, 1000], "the step after a stop waits as well: the camera still turns");
    assert_eq!(rig.head(), (0, 0));
}

#[test]
fn a_step_that_reaches_the_camera_late_is_waited_for() {
    for late in [300, 900] {
        let rig = camera();
        *rig.device.late.lock().unwrap() = Duration::from_millis(late);
        rig.controls.run_line("U20 D20 U20 D20").unwrap();
        rig.run_to(20_000);
        let late = u128::from(late);
        assert_eq!(rig.sent(), [0, 1000 + late, 2000 + late, 3000 + late]);
        assert_eq!(rig.head(), (0, 0), "{late} ms late");
    }
}

#[test]
fn a_stop_inside_a_larger_turn_does_not_hurry_the_next_step() {
    let rig = camera();
    let (go_on, halfway) = channel();
    *rig.device.halfway.lock().unwrap() = Some(halfway);
    rig.controls.run_line("L45").unwrap();
    rig.until("the first step of three", |rig| rig.head() == (1, 0));
    rig.controls.stop();
    rig.controls.run_line("R15").unwrap();
    go_on.send(()).unwrap();
    rig.run_to(20_000);
    assert_eq!((rig.sent(), rig.head()), (vec![0, 2800], (2, 0)), "Port OS makes all three, and then the fourth is made");
}

#[test]
fn a_hold_that_waits_behind_a_line_changes_nothing_for_it() {
    // What is queued still counts.
    let vacuum = rig_of(false, None, None);
    vacuum.controls.run_line("F0.6 W3").unwrap();
    vacuum.hold("nod", "F0.1 B0.1");
    let refused = vacuum.controls.run_line("F0.6").unwrap_err().to_string();
    assert!(refused.contains("queue full"), "{refused}");
    assert_eq!(vacuum.controls.status().holding.unwrap().name, "nod", "a refused line ends no hold");

    // The first step comes to the end of the range.
    let rig = rig_of(true, Some(0), None);
    rig.controls.run_line("U20 R15").unwrap();
    rig.hold("sway", "R15 L15");
    rig.run_to(2500);
    assert_eq!((rig.sent().len(), rig.head()), (3, (-2, 0)), "the rest of the line, and then the first pass");
    assert_eq!(rig.controls.status().holding.unwrap().passes, 1);
}

#[test]
fn a_hold_repeats_on_its_beat_and_its_release_finishes_the_pass() {
    let rig = camera();
    rig.hold("nod", "U20 D20");
    rig.run_to(8500);
    let holding = rig.controls.status().holding.unwrap();
    assert_eq!((holding.name.as_str(), holding.passes, holding.releasing), ("nod", 5, false));
    rig.controls.release_hold("released");
    assert!(rig.controls.status().holding.unwrap().releasing);
    rig.run_to(10_500);
    rig.ended("nod ended after 5 times: released");
    assert_eq!(rig.sent(), (0..10).map(|n| n * 1000).collect::<Vec<_>>());
    assert_eq!(rig.head(), (0, 0));
    let ended = HoldNews::Ended { name: "nod".into(), passes: 5, why: "released".into() };
    assert_eq!(*rig.news.lock().unwrap(), [HoldNews::Started { name: "nod".into(), every: EVERY }, ended]);
}

#[test]
fn a_hold_begins_after_a_wait_and_takes_a_new_beat_without_a_new_start() {
    let rig = camera();
    let nod = |wait: u64, every| rig.controls.hold_after(Some(Duration::from_millis(wait)), "nod", rig.items("U20 D20"), every);
    nod(700, EVERY).unwrap();
    rig.run_to(3000);
    let id = nod(1700, EVERY * 2).unwrap();
    rig.run_to(10_000);
    assert_eq!(rig.controls.status().holding.unwrap().id, id, "it belongs to whoever asked last");
    let begun: Vec<u128> = rig.sent().chunks(2).map(|pass| pass[0]).collect();
    assert_eq!(begun, [700, 2700, 4700, 8700]);
    assert_eq!(rig.controls.status().holding.unwrap().passes, 4);
    assert_eq!(rig.news.lock().unwrap().len(), 1, "it is one hold");
}

#[test]
fn what_is_to_run_only_if_the_robot_is_free_takes_over_nothing_and_is_no_action() {
    let camera = camera();
    let runs = |rig: &Rig| rig.controls.run_if_free(rig.items("W0.1 R15"), 5000).unwrap();
    camera.run_to(1000);
    assert!(runs(&camera));
    assert!(!runs(&camera), "one is queued");
    // What is to come at once, before the controls' thread has seen it, counts too.
    camera.run_to(3000);
    camera.controls.press_turn(Direction::Up);
    assert!(!runs(&camera) && camera.controls.status().turning == Some(Direction::Up));
    assert!(camera.controls.release_turn(Direction::Up));
    camera.controls.stop();
    camera.until("the stop", |rig| runs(rig));
    camera.run_to(6000);
    camera.hold("nod", "U20 D20");
    assert!(!runs(&camera));
    camera.run_to(8500);
    assert!(!runs(&camera) && !camera.controls.status().holding.unwrap().releasing);
    camera.controls.release_hold("released");
    assert!(!runs(&camera), "its last pass is not over");
    camera.run_to(12_000);
    let idle = camera.controls.idle();
    assert!(idle >= Duration::from_secs(5) && runs(&camera) && camera.controls.idle() >= idle);

    let vacuum = rig_of(false, None, None);
    vacuum.controls.press(Motion::Forward);
    assert!(!runs(&vacuum) && vacuum.controls.status().held == Some(Motion::Forward));
    vacuum.controls.stop();
    vacuum.until("the stop", |rig| runs(rig));
    drop(vacuum);

    // STOP can return while the held step is on its way to the fake. Check the trip home on
    // a fresh vacuum so a late arrival cannot count as a move by the idle macro.
    let vacuum = rig_of(false, None, None);
    assert!(runs(&vacuum));
    vacuum.controls.go_home();
    assert!(!runs(&vacuum) && vacuum.controls.status().going_home);
    vacuum.run_to(20_000);
    assert_eq!(vacuum.sent(), Vec::<u128>::new());
    vacuum.controls.run_line("F0.1").unwrap();
    vacuum.until("the droid drives again", |rig| !rig.sent().is_empty());
    vacuum.controls.stop_for_good().unwrap();
    assert!(vacuum.controls.run_if_free(vacuum.items("R15"), 5000).unwrap_err().contains("the run is ending"));
}

#[test]
fn a_pass_that_is_too_slow_leaves_beats_out_and_none_is_made_up() {
    let rig = camera();
    rig.hold("bow", "U20 D20 L15 R15 L15");
    rig.run_to(18_500);
    let begun: Vec<u128> = rig.sent().chunks(5).map(|pass| pass[0]).collect();
    assert_eq!(begun, [0, 6000, 12_000, 18_000]);
}

#[test]
fn stop_and_every_other_move_end_a_hold() {
    let rig = camera();
    rig.hold("nod", "U20 D20");
    rig.run_to(2500);
    rig.controls.stop();
    rig.ended("nod ended after 2 times: STOP");
    rig.run_to(9000);
    assert_eq!((rig.sent().len(), rig.head()), (3, (0, 1)), "STOP leaves the pass where it is");

    // A line goes after the rest of the pass.
    rig.hold("nod", "U20 D20");
    rig.until("the pass", |rig| rig.sent().len() == 4);
    rig.controls.run_line("L15").unwrap();
    rig.ended("nod ended after 1 time: another move");
    rig.run_to(20_000);
    assert_eq!((rig.sent().len(), rig.head()), (6, (1, 1)));

    rig.hold("nod", "U20 D20");
    rig.until("the pass", |rig| rig.sent().len() == 7);
    rig.controls.click(Motion::TurnRight);
    rig.ended("nod ended after 1 time: another move");
    rig.controls.stop_because("the task was called off");
    assert_eq!(rig.news.lock().unwrap().len(), 6, "a hold ends once");
}

#[test]
fn a_new_hold_takes_over_at_the_end_of_the_pass() {
    let rig = camera();
    rig.hold("nod", "U20 D20");
    rig.run_to(500);
    rig.hold("sway", "L15 R15");
    assert_eq!(rig.controls.status().holding.unwrap().name, "sway");
    rig.run_to(2500);
    assert_eq!((rig.sent().len(), rig.head()), (3, (1, 0)));
    let news = rig.news.lock().unwrap().clone();
    assert_eq!(news[1], HoldNews::Ended { name: "nod".into(), passes: 1, why: "another hold was started".into() });
    assert_eq!(news[2], HoldNews::Started { name: "sway".into(), every: EVERY });
    assert_eq!(rig.controls.status().hold_ended, None);
}

#[test]
fn a_hold_ends_after_five_minutes_without_an_action() {
    let rig = camera();
    rig.hold("nod", "U20 D20");
    rig.run_to(201_500);
    rig.controls.action();
    rig.run_to(501_500);
    assert_eq!(rig.controls.status().holding.unwrap().passes, 251);
    rig.run_to(502_500);
    rig.ended("nod ended after 251 times: no click or key for 5 minutes");
    assert_eq!(rig.head(), (0, 0));
}

#[test]
fn an_error_ends_a_hold_and_the_command_is_not_repeated() {
    for camera in [true, false] {
        let rig = rig_of(camera, None, Some((3, RobotError::OutcomeUnknown("no reply".into()))));
        rig.hold("nod", if camera { "U20 D20" } else { "F0.1 B0.1" });
        rig.clock.time.lock().unwrap().1 = Duration::from_mins(1);
        let passes = if camera { 2 } else { 3 };
        let why = RobotError::OutcomeUnknown("no reply".into());
        rig.ended(&format!("nod ended after {passes} times: {why}"));
        rig.run_to(60_000);
        assert_eq!(rig.sent().len(), 3, "camera: {camera}");
    }
}

#[test]
fn a_hold_ends_at_the_end_of_the_cameras_range() {
    let rig = rig_of(true, Some(1), None);
    rig.hold("climb", "U20");
    rig.run_to(20_000);
    rig.ended("climb ended after 2 times: the camera is at the end of its range");
    assert_eq!(rig.head(), (0, 1));
}

#[test]
fn a_vacuums_next_pass_waits_for_the_answer_to_the_last() {
    let rig = rig_of(false, None, None);
    rig.hold("nod", "F0.1 B0.1");
    // A pass drives for a second and is answered a second later: the beat is every 2 s, and holds.
    rig.run_to(6500);
    assert_eq!(rig.sent().len(), 4, "{:?}", rig.sent());
    rig.hold("sway", "F0.3 B0.3");
    rig.run_to(20_000);
    // Two seconds of driving and one until the answer: every other beat.
    let sent = rig.sent();
    assert!(sent[4..].windows(2).all(|two| (3800..=4200).contains(&(two[1] - two[0]))), "{sent:?}");
}

#[test]
fn a_hold_that_cannot_work_is_refused_with_the_reason() {
    let refused = |rig: &Rig, items: Vec<Item>| {
        let why = rig.controls.hold("it", items, EVERY).unwrap_err();
        assert_eq!(rig.controls.status().last_error, Some(why.clone()));
        assert_eq!(rig.controls.status().holding, None);
        why
    };
    let rig = camera();
    let missing = Item::Macro { name: "gone".into(), scale: 1.0 };
    assert_eq!(refused(&rig, vec![missing]), "no macro named gone");
    assert_eq!(refused(&rig, rig.items(&"U20 ".repeat(61))), "too long to hold: 61.0 s, at most 60.0 s");
    let drive = Item::Move(MoveCmd { velocity: 0.3, omega: 0.0, duration_ms: 1000 });
    assert!(refused(&rig, vec![drive]).contains("this camera cannot drive"));
    let vacuum = rig_of(false, None, None);
    assert_eq!(refused(&vacuum, vec![Item::Tilt(20.0)]), "this robot does not tilt");
    rig.controls.stop_for_good().unwrap();
    assert!(refused(&rig, rig.items("U20")).contains("the run is ending"));
    assert_eq!((rig.sent().len(), vacuum.sent().len()), (0, 0));
}
