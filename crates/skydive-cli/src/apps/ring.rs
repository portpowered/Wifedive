//! Ring scheduler. Input, video and the outgoing mixer do not wait for a PTZ response.
pub mod book;
mod motor;
pub mod speaker;
use super::io_failure;
use super::{Device, Failure, Memory, RunArgs, device::failure};
use book::{Program, Step};
use motor::Motor;
use skydive_roborock::{CameraFrame, RobotError, portos::Position};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
pub const DIRECTIONS: [&str; 4] = ["UP", "DOWN", "LEFT", "RIGHT"];
const RATES: [f64; 2] = [42., 34.];
// One provider request is always bounded, even if the controller disappears.
// Eight segments cover a full pan at the measured speed, including margin.
pub const HOLD_MS: u32 = 2000;
pub const HOLD_SEGMENTS: u32 = 8;

pub fn define(m: &mut Memory, line: &str) -> Result<(), Failure> {
    let (name, body) = line.split_once('=').ok_or_else(|| Failure::usage("expected name=steps"))?;
    book::change(m, name, Some(body), book::pinned(m, name), false)
}
#[derive(Default)]
#[allow(clippy::struct_excessive_bools)] // Independent RTC, motion and homing states.
pub struct Head {
    pub trace: super::Timings,
    pub blocked: bool,
    queue: Program,
    hold: Option<(usize, u32)>,
    pending: Option<Motor>,
    due: Option<Instant>,
    pub follow: Option<Target>,
    pub speaker: speaker::Lane,
    pub label: String,
    pub offset: [f64; 2],
    previous: Option<Position>,
    pub uncertain: bool,
    pub controls: [[bool; 4]; 2],
    step_ready: Option<Instant>,
    stalled: bool,
    tracked: usize,
    candidate: Option<(usize, Instant)>,
    last: Option<Instant>,
    returning: bool,
    home_turns: usize,
    waiting_audio: bool,
    pub started: bool,
    pub announcing: bool,
}
impl Head {
    pub fn simulation() -> Self {
        let mut h = Self::default();
        h.controls = [[true; 4]; 2];
        h
    }
    pub fn configure(args: &RunArgs, m: &mut Memory) -> Result<Self, Failure> {
        let mut head = Self::default();
        head.controls = [[true; 4]; 2];
        head.follow = args.follow;
        if args.application == Some(super::Tab::RingCamera) {
            m.library = book::Library::open(m, args.endpoint_id.as_deref())?;
        }
        for line in &args.define_macro {
            define(m, line)?;
        }
        if let Some(name) = &args.ring_macro {
            head.start(m, name)?;
        }
        Ok(head)
    }
    pub fn stopping(&self) -> bool {
        self.pending.as_ref().is_some_and(Motor::cancelled)
    }
    pub fn active(&self) -> bool {
        self.hold.is_some()
            || self.pending.is_some()
            || !self.queue.is_empty()
            || self.returning
            || self.due.is_some()
            || self.follow.is_some()
            || self.speaker.busy()
    }
    pub fn emergency(&mut self) {
        self.announcing = false;
        self.stop();
    }
    pub fn stop(&mut self) {
        self.queue.clear();
        self.hold = None;
        self.follow = None;
        self.returning = false;
        self.due = None;
        self.waiting_audio = false;
        self.label.clear();
        if !self.announcing {
            self.speaker.stop();
        }
        if let Some(job) = &self.pending {
            job.interrupt();
        }
    }
    pub fn check_controls(&self) -> Result<(), Failure> {
        if self.blocked && self.queue.iter().any(|s| matches!(s, Step::Turn(..) | Step::Home)) {
            return Err(Failure::usage("Check camera and Set origin before moving"));
        }
        if self.queue.iter().any(|step| match step {
            Step::Turn(i, ms) => !self.controls[usize::from(ms.is_some())][*i],
            Step::Home => !self.controls[0].iter().all(|v| *v),
            _ => false,
        }) || (self.follow.is_some() && !self.controls[0].iter().all(|v| *v))
        {
            return Err(Failure::usage("camera lacks required step or bounded move and stop controls"));
        }
        Ok(())
    }
    pub fn start(&mut self, m: &Memory, name: &str) -> Result<(), Failure> {
        let name = name.trim();
        if name.eq_ignore_ascii_case("stop") {
            self.emergency();
            return Ok(());
        }
        let key = name.to_ascii_lowercase();
        let body = book::lookup(m, &key).unwrap_or(name);
        let program = book::compile(m, body, book::is_device(m, &key))?;
        self.play(program, name)
    }
    pub fn play(&mut self, program: Program, name: &str) -> Result<(), Failure> {
        if self.pending.is_some() {
            return Err(Failure::failed("Waiting for camera receipt. STOP cancels motion"));
        }
        self.stop();
        self.queue = program;
        if let Err(e) = self.check_controls() {
            self.queue.clear();
            return Err(e);
        }
        name.clone_into(&mut self.label);
        Ok(())
    }
    pub fn hold(&mut self, direction: usize) -> Result<(), Failure> {
        self.play([Step::Turn(direction, Some(HOLD_MS))].into(), DIRECTIONS[direction])?;
        self.hold = Some((direction, HOLD_SEGMENTS - 1));
        Ok(())
    }
    pub fn holding(&self) -> bool {
        self.hold.is_some()
    }
    fn accept(&mut self, i: usize, moved: f64) -> Result<(), Failure> {
        let axis = i / 2;
        self.offset[axis] += if i.is_multiple_of(2) { moved } else { -moved };
        self.trace.event(||serde_json::json!({"ptz":"position","direction":DIRECTIONS[i],"moved_deg":moved,"tilt_deg":self.offset[0],"pan_deg":-self.offset[1],"uncertain":self.uncertain}));
        eprintln!("Ring step {} moved={moved:.2} tilt={} left={}", DIRECTIONS[i], self.offset[0], self.offset[1]);
        if moved <= 0. {
            self.hold = None;
            self.follow = None;
            if self.returning {
                return Err(Failure::failed("Ring reached a limit before home"));
            }
        }
        Ok(())
    }
    fn receipt(&mut self, i: usize, p: Position) -> Result<(), Failure> {
        if let Some(prev) = self.previous {
            for axis in 0..2 {
                let change = if axis == i / 2 { if i == 0 || i == 3 { p.moved } else { -p.moved } } else { 0. };
                if prev.anchored[axis] != p.anchored[axis] || (prev.degrees[axis] + change - p.degrees[axis]).abs() > 2. {
                    self.uncertain = true;
                }
            }
        }
        self.previous = Some(p);
        self.accept(i, p.moved)
    }
    fn complete(&mut self) -> Result<(), Failure> {
        if let Some(job) = self.pending.take() {
            let i = job.direction;
            let timed = job.ms.is_some();
            eprintln!("Ring receipt after {}ms", job.started.elapsed().as_millis());
            let started = job.started;
            let receipt = job.join().map_err(failure);
            self.trace.event(|| {
                serde_json::json!({"ptz":"receipt","direction":DIRECTIONS[i],"wait_ms":started.elapsed().as_millis(),
                "ok":receipt.is_ok(),"cancelled_before_send":matches!(receipt,Ok(None))})
            });
            let Some(p) = receipt? else { return Ok(()) };
            if self.returning && self.home_turns > 0 && p.moved > self.offset[i / 2].abs() + 6.0 {
                self.uncertain = true;
            }
            if !timed {
                self.step_ready = Some(Instant::now() + Duration::from_millis(700));
            }
            self.receipt(i, p)?;
            let delay = if self.returning && self.inverse().is_none() {
                1900
            } else if self.follow.is_some() {
                850
            } else if self.holding() {
                0
            } else if timed {
                100
            } else {
                430
            };
            self.due = Some(Instant::now() + Duration::from_millis(delay));
        }
        Ok(())
    }
    fn turn(&mut self, device: &mut Device, i: usize, ms: Option<u32>) -> Result<(), Failure> {
        if self.blocked {
            return Err(Failure::usage("Check camera and Set origin before moving"));
        }
        match device {
            Device::Ring(c) => {
                if !c.rtc().connected()
                    || skydive_roborock::Camera::latest(c.as_ref()).is_none_or(|f| f.captured.elapsed() > Duration::from_secs(2))
                {
                    return Err(Failure::failed("Ring video stale. Motion cancelled"));
                }
                self.pending = Some(Motor::start(Arc::clone(c), i, ms, self.trace.clone()));
            }
            Device::TestHead(scene) => {
                self.trace.event(|| serde_json::json!({"ptz":"request","direction":DIRECTIONS[i],"duration_ms":ms,"simulated":true}));
                let distance = scene.turn(i, ms);
                self.accept(i, distance)?;
                self.due = Some(Instant::now() + Duration::from_millis(u64::from(ms.unwrap_or(85))));
            }
            _ => return Err(Failure::usage("select Ring")),
        }
        Ok(())
    }
    fn inverse(&self) -> Option<(usize, Option<u32>)> {
        let (axis, &value) = self.offset.iter().enumerate().find(|(_, n)| n.abs() > 2.5)?;
        let distance = value.abs();
        let ms = if self.controls[1][2 * axis + usize::from(value > 0.)] && (distance < 12.5 || distance > 17.5 && (distance % 15.0) > 2.5)
        {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let ms = (distance * 1000. / RATES[axis]).round().clamp(100., 2000.) as u32;
            Some(ms)
        } else {
            None
        };
        Some((2 * axis + usize::from(value > 0.), ms))
    }
    pub fn tick(&mut self, device: &mut Device, m: &Memory) -> Result<(), Failure> {
        if self.queue.iter().any(|a| matches!(a, Step::Cue(_))) && !speaker::Lane::ready(device) {
            self.stop();
            return Err(Failure::usage("Ring speaker unavailable. No further actions sent"));
        }
        if self.speaker.failed() {
            self.stop();
            return Err(Failure::failed("Camera speaker interrupted"));
        }
        if self.pending.as_ref().is_some_and(|p| !p.finished()) {
            if device.frame().is_none_or(|f| f.captured.elapsed() > Duration::from_secs(2)) {
                self.stop();
                self.stalled = true;
            }
            return Ok(());
        }
        self.complete()?;
        if std::mem::take(&mut self.stalled) {
            return Err(Failure::failed("Ring video stalled during movement"));
        }
        if self.step_ready.is_some_and(|t| Instant::now() < t)
            || self.due.is_some_and(|t| Instant::now() < t)
            || self.waiting_audio && self.speaker.busy()
        {
            return Ok(());
        }
        self.due = None;
        self.waiting_audio = false;
        if self.returning {
            if self.uncertain {
                return Err(Failure::usage("Ring reference changed. Set origin before Home"));
            }
            if let Some((i, ms)) = self.inverse() {
                // A delayed keyframe must never cause blind homing. Wait briefly for a fresh picture.
                if let Device::Ring(c) = device
                    && c.rtc().connected()
                    && let Some(f) = skydive_roborock::Camera::latest(c.as_ref())
                    && (Duration::from_secs(2)..Duration::from_secs(7)).contains(&f.captured.elapsed())
                {
                    return Ok(());
                }
                if !self.controls[usize::from(ms.is_some())][i] {
                    return Err(Failure::usage("return direction unsupported"));
                }
                self.home_turns += 1;
                if self.home_turns > 36 {
                    return Err(Failure::failed("Ring return exceeded travel budget"));
                }
                return self.turn(device, i, ms);
            }
            self.returning = false;
            eprintln!("Ring home reached");
        }
        while let Some(step) = self.queue.pop_front() {
            match step {
                Step::Turn(i, ms) => return self.turn(device, i, ms),
                Step::Home => {
                    self.returning = true;
                    self.home_turns = 0;
                }
                Step::Stop => self.stop(),
                Step::Wait(ms) => self.due = Some(Instant::now() + Duration::from_millis(u64::from(ms))),
                Step::Cue(a) => {
                    self.waiting_audio = !a.parallel;
                    self.speaker.play(device, m, a)?;
                    if !self.waiting_audio {
                        continue;
                    }
                }
            }
            return Ok(());
        }
        // The previous turn completed with a receipt. Never overlap turns or
        // renew on a missing receipt. Release and stale video clear the hold.
        if let Some((direction, remaining)) = self.hold.take()
            && remaining > 0
        {
            self.hold = Some((direction, remaining - 1));
            return self.turn(device, direction, Some(HOLD_MS));
        }
        self.track(device)
    }
    fn track(&mut self, device: &mut Device) -> Result<(), Failure> {
        if let Some(color) = self.follow
            && let Some(f) = device.frame()
            && self.last != Some(f.captured)
        {
            self.last = Some(f.captured);
            let Some(i) = locate(&f, color) else {
                self.candidate = None;
                return Ok(());
            };
            if let Some((prev, since)) = self.candidate
                && i == prev
            {
                if since.elapsed() >= Duration::from_millis(180) {
                    self.candidate = None;
                    self.tracked += 1;
                    if self.tracked >= 12 {
                        self.follow = None;
                    }
                    return self.turn(device, i, None);
                }
            } else {
                self.candidate = Some((i, Instant::now()));
            }
        }
        if !self.active() {
            self.label.clear();
        }
        Ok(())
    }
    pub fn begin_finish(&mut self, home: bool) -> bool {
        let unfinished = !self.queue.is_empty() || self.returning;
        self.emergency();
        self.returning = home;
        self.home_turns = 0;
        unfinished
    }
    pub fn origin(&mut self) -> Result<(), Failure> {
        if self.active() {
            return Err(Failure::failed("stop before setting origin"));
        }
        self.blocked = false;
        self.trace.event(|| serde_json::json!({"ptz":"origin"}));
        self.offset = [0.; 2];
        self.previous = None;
        self.uncertain = false;
        Ok(())
    }
}
impl Drop for Head {
    fn drop(&mut self) {
        self.stop();
        if let Some(job) = self.pending.take() {
            let _ = job.join();
        }
    }
}
#[derive(Clone, Copy, Debug, clap::ValueEnum)]
pub enum Target {
    Red,
    Green,
    Blue,
    Teal,
}
impl Target {
    fn matches(self, [r, g, b]: [u8; 3]) -> bool {
        let (main, other) = match self {
            Self::Red => (r, g.max(b)),
            Self::Green => (g, r.max(b)),
            Self::Blue => (b, r.max(g)),
            Self::Teal => return g.min(b) > 110 && g.saturating_sub(r) > 40 && b.saturating_sub(r) > 35 && b.abs_diff(g) < 45,
        };
        main > 140 && main.saturating_sub(other) > 75
    }
}
// Require a dominant, saturated color and a clustered target. Ignore small specks and stale frames.
fn locate(f: &CameraFrame, target: Target) -> Option<usize> {
    if !f.is_complete() || f.captured.elapsed() > Duration::from_millis(750) {
        return None;
    }
    let (mut count, mut x, mut y, mut xx, mut yy) = (0u64, 0u64, 0u64, 0u64, 0u64);
    let (w, h) = (u64::from(f.width), u64::from(f.height));
    for row in (0..h).step_by(6) {
        for col in (0..w).step_by(6) {
            let idx = usize::try_from((row * w + col) * 4).ok()?;
            let rgb = &f.rgba[idx..idx + 3];
            if target.matches([rgb[0], rgb[1], rgb[2]]) {
                count += 1;
                x += col;
                y += row;
                xx += col * col;
                yy += row * row;
            }
        }
    }
    if count < 10 || count * 36 * 250 < w * h {
        return None;
    }
    let (a, b) = (x / count, y / count);
    if xx / count - a * a > w * w / 32 || yy / count - b * b > h * h / 16 {
        return None;
    }
    let (dx, dy) = (a.abs_diff(w / 2) * 100 / w, b.abs_diff(h / 2) * 100 / h);
    if dx > 14 && dx >= dy {
        Some(if a > w / 2 { 3 } else { 2 })
    } else if dy > 20 {
        Some(usize::from(b > h / 2))
    } else {
        None
    }
}

/// Local pan/tilt fixture with a moving red target and two stationary landmarks.
pub struct Scene {
    pos: [f64; 2],
    start: Instant,
}
impl Scene {
    pub fn new() -> Self {
        Self { pos: [0., 0.], start: Instant::now() }
    }
    fn turn(&mut self, i: usize, ms: Option<u32>) -> f64 {
        let axis = &mut self.pos[i / 2];
        let old = *axis;
        let d = ms.map_or(15., |t| f64::from(t) * RATES[i / 2] / 1000.);
        *axis = (*axis + if i.is_multiple_of(2) { d } else { -d }).clamp(-75., 75.);
        (old - *axis).abs()
    }
    pub fn frame(&self) -> CameraFrame {
        let mut pixels = [32, 42, 52, 255].repeat(360 * 216);
        let phase = i32::try_from(self.start.elapsed().as_millis() / 16 % 400).unwrap_or_default();
        for (k, (x, y)) in [(80 + (phase - 200).abs(), 108), (94, 48), (268, 168)].into_iter().enumerate() {
            #[allow(clippy::cast_possible_truncation)]
            let (x, y) = (x + (self.pos[1] * 56. / 15.) as i32, y + (self.pos[0] * 52. / 15.) as i32);
            for j in (y - 16).max(0)..(y + 16).min(216) {
                for i in (x - 16).max(0)..(x + 16).min(360) {
                    pixels[usize::try_from((j * 360 + i) * 4).unwrap_or_default() + k] = 232;
                }
            }
        }
        CameraFrame { rgba: Arc::new(pixels), width: 360, height: 216, captured: Instant::now() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hold_renews_only_until_release_or_axis_limit() {
        let dir = tempfile::tempdir().unwrap();
        let m = Memory::open(dir.path()).unwrap();
        let mut device = Device::TestHead(Scene::new());
        let mut h = Head::simulation();
        h.hold(3).unwrap();
        h.tick(&mut device, &m).unwrap();
        assert_eq!(h.offset[1], -68.);
        h.due = None;
        h.tick(&mut device, &m).unwrap();
        assert_eq!(h.offset[1], -75.);
        h.due = None;
        h.tick(&mut device, &m).unwrap();
        assert!(!h.holding());
        h.hold(2).unwrap();
        h.tick(&mut device, &m).unwrap();
        h.stop();
        h.tick(&mut device, &m).unwrap();
        assert_eq!(h.offset[1], -7.);
        assert!(!h.active());
    }

    #[test]
    fn teal_requires_both_channels_without_gray_or_pure_blue() {
        assert!(Target::Teal.matches([50, 150, 150]));
        for rgb in [[80, 80, 80], [10, 10, 240], [60, 215, 125]] {
            assert!(!Target::Teal.matches(rgb));
        }
    }
    #[test]
    fn tracking_rejects_stale_incomplete_noisy_or_ambiguous_frames() {
        let mut frame = Scene::new().frame();
        assert_eq!(locate(&frame, Target::Green), Some(0));
        assert_eq!(locate(&frame, Target::Blue), Some(1));
        frame.captured = Instant::now().checked_sub(Duration::from_secs(2)).unwrap_or(frame.captured);
        assert_eq!(locate(&frame, Target::Blue), None);
        frame.captured = Instant::now();
        frame.rgba = Arc::new(vec![]);
        assert_eq!(locate(&frame, Target::Blue), None);
        frame.rgba = Arc::new([255, 0, 0, 255].repeat(360 * 216));
        assert_eq!(locate(&frame, Target::Red), None);
        let mut blank = vec![0; 360 * 216 * 4];
        blank[0] = 255;
        frame.rgba = Arc::new(blank);
        assert_eq!(locate(&frame, Target::Red), None);
    }
}
