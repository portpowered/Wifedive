//! W11, the executor: one input thread running one command at a time through an [`InputSink`],
//! with the held-input ledger and the reflex path (windows plan §5.2-§5.3, core spec §7).
//!
//! The reflex path does not go through the loop. The physical input monitor bumps the shared
//! [`InputEpoch`]; the executor reads it before every step (text in chunks of
//! [`Config::text_chunk`] characters, a drag in steps [`Config::step`] apart: 8 ms unless the
//! instance's `input_step_ms` says otherwise). If it has moved since the command was dispatched,
//! the executor releases everything it holds and reports [`Outcome::Interrupted`]; the loop then
//! decides the results and the NACK. The ledger is also released when the executor stops, when its
//! thread ends (normally or by a panic), and on [`ExecutorHandle::release_all`] (stop, hangup,
//! close, lock, session switch).
//!
//! Before each pointer step and each key step the executor asks its [`MapSource`] whether the step
//! may go ahead (the driver's display grant answers); a refusal fails the command with its reason
//! before anything more is sent. Releases are never asked about.

mod injection;
mod maps;
mod text;
mod thread;

pub use maps::{Config, DEFAULT_STEP, EpochMaps, FixedMap, MapSource, RelativeMode, WHEEL_PER_PX};
pub use thread::{ExecutorHandle, SubmitError, spawn};

use std::sync::Arc;
use std::time::Instant;

use portos_desktop_contract::keys::Key;

use crate::command::{Button, Command, Coord, HeldInput, KeyRef, Ledger, ReleaseEvent};
use crate::coords::{DesktopDelta, OutOfBounds, Picture, ScreenPx, desktop_delta_to_screen};
use crate::edge::{CoordEpoch, ExecReport, Execute, Failure, InputEpoch, Outcome, SpotlightError};
use crate::keymap::{self, Combo, Modifier, Translation};
use crate::sink::{Axis, InputSink, KeyPhase, SinkError};
use crate::spotlight::{Action, Search};
use crate::timing::StepKind;

const ENTER: Key = Key { vk: 0x0D, extended: false };
const TAB: Key = Key { vk: 0x09, extended: false };
/// The modifier virtual keys (`WinUser.h`).
const VK_SHIFT: u16 = 0x10;
const VK_CONTROL: u16 = 0x11;
const VK_MENU: u16 = 0x12;
const VK_LWIN: u16 = 0x5B;
const MODIFIER_VKS: [u16; 4] = [VK_SHIFT, VK_CONTROL, VK_MENU, VK_LWIN];
/// The most steps one drag takes, however long.
const DRAG_STEPS_MAX: f64 = 240.0;

/// Why a step stopped the command.
enum Stop {
    Interrupted,
    Failed(Failure),
}

impl From<Failure> for Stop {
    fn from(f: Failure) -> Self {
        Self::Failed(f)
    }
}

impl From<SinkError> for Stop {
    fn from(e: SinkError) -> Self {
        Self::Failed(Failure::Sink(e.0))
    }
}

impl From<OutOfBounds> for Stop {
    fn from(e: OutOfBounds) -> Self {
        Self::Failed(Failure::OutOfBounds(e))
    }
}

impl From<keymap::KeyError> for Stop {
    fn from(e: keymap::KeyError) -> Self {
        Self::Failed(Failure::Key(e))
    }
}

type Step = Result<(), Stop>;

/// The command runner. It is the whole executor minus the thread, so tests can drive it
/// synchronously; [`spawn`] puts it on the input thread.
pub struct Executor<S: InputSink> {
    sink: S,
    maps: Arc<dyn MapSource>,
    epoch: InputEpoch,
    cfg: Config,
    ledger: Ledger,
    search: Search,
    display: CoordEpoch,
    /// The pointer as last seen, and the input epoch it was seen at. Real input or a release moves the epoch,
    /// and the pointer with it, so a cache from an older epoch is not trusted.
    pointer: Option<(ScreenPx, u64)>,
    /// The epoch the last time the ledger was looked at while idle.
    seen: u64,
    timing: crate::timing::StepTimes,
}

impl<S: InputSink> Executor<S> {
    pub fn new(sink: S, maps: Arc<dyn MapSource>, epoch: InputEpoch, cfg: Config) -> Self {
        let seen = epoch.get();
        Self {
            search: Search::default(),
            display: CoordEpoch(0),
            sink,
            maps,
            epoch,
            cfg,
            ledger: Ledger::new(),
            pointer: None,
            seen,
            timing: crate::timing::StepTimes::default(),
        }
    }

    #[must_use]
    pub fn ledger(&self) -> &Ledger {
        &self.ledger
    }

    /// Install the input thread's overlay publisher.
    pub fn set_spotlight_box(&mut self, show: crate::spotlight::ShowBox) {
        self.search.show = Some(show);
    }

    /// Runs one command to its end and reports it.
    pub fn execute(&mut self, job: &Execute) -> ExecReport {
        let started = Instant::now();
        self.timing = crate::timing::StepTimes::default();
        let before: Vec<HeldInput> = self.with_ledger(|l| l.iter().copied().collect());
        let outcome = match self.run(job) {
            Ok(()) => Outcome::Succeeded,
            Err(Stop::Interrupted) => Outcome::Interrupted,
            Err(Stop::Failed(f)) => {
                self.release_since(&before);
                Outcome::Failed(f)
            }
        };
        self.timing.epoch = job.epoch.0;
        if matches!(job.cmd, Command::Click { .. } | Command::Scroll { .. })
            && let Some((p, _)) = self.pointer
            && let Some(map) = self.maps.mapper(job.epoch)
        {
            self.timing.target = map.display().observation_tile(p);
        }
        self.seen = job.input_epoch;
        let held = self.with_ledger(|l| l.modifiers());
        ExecReport {
            id: job.id.clone(),
            command: job.cmd.clone(),
            outcome,
            started,
            finished: Instant::now(),
            held,
            timing: std::mem::take(&mut self.timing),
        }
    }

    fn pace(&mut self) {
        let start = Instant::now();
        self.sink.pause(self.cfg.step);
        self.timing.pacing_requested += self.cfg.step;
        self.timing.input.pacing += start.elapsed();
    }

    fn with_ledger<T>(&mut self, run: impl FnOnce(&mut Ledger) -> T) -> T {
        let start = Instant::now();
        let result = run(&mut self.ledger);
        self.timing.ledger += start.elapsed();
        result
    }

    /// Releases everything held, best effort (a failed release is not retried). The reflex path,
    /// `computer.stop`, hangup, close, lock and session switch all end here.
    pub fn release_all(&mut self) {
        self.release_held(false);
    }

    fn release_held(&mut self, explicit: bool) {
        self.search.cancel();
        for event in self.with_ledger(Ledger::release_all) {
            // Best effort: if Windows refuses input there is nothing more to do.
            let release = |sink: &mut S| match event {
                ReleaseEvent::Key(k) => sink.key(k, false),
                ReleaseEvent::Char(c) => sink.char_key(c, KeyPhase::Up),
                ReleaseEvent::Button(b) => sink.button(b, false),
            };
            let _ = if explicit { self.inject(StepKind::Release, release) } else { self.cleanup(release) };
        }
    }

    /// After a failed command: releases what that command put down (the latest first), keeping what was held
    /// before it started (the model's own `hold`s). Best effort.
    fn release_since(&mut self, before: &[HeldInput]) {
        let mine: Vec<HeldInput> = self.with_ledger(|l| l.iter().copied().filter(|h| !before.contains(h)).collect());
        for h in mine.into_iter().rev() {
            self.with_ledger(|l| l.up(h));
            // Best effort: if Windows refuses input there is nothing more to do.
            let _ = match h {
                HeldInput::Key { key, .. } => self.cleanup(|sink| sink.key(key, false)),
                HeldInput::Char(c) => self.cleanup(|sink| sink.char_key(c, KeyPhase::Up)),
                HeldInput::Button(b) => self.cleanup(|sink| sink.button(b, false)),
            };
        }
    }

    /// For an idle executor: releases what is held if real input has happened since it was last
    /// looked at.
    pub fn idle_check(&mut self) {
        self.search.poll(Instant::now());
        let now = self.epoch.get();
        if now != self.seen {
            self.seen = now;
            self.release_all();
        }
    }

    /// The step guard: if the epoch has moved since `base`, release everything and stop.
    fn guard(&mut self, base: u64) -> Step {
        if self.epoch.await_permission(base) {
            Ok(())
        } else {
            self.release_all();
            Err(Stop::Interrupted)
        }
    }

    fn run(&mut self, job: &Execute) -> Step {
        let base = job.input_epoch;
        if !matches!(job.cmd, Command::Release) {
            self.guard(base)?;
        }
        if self.seen != base {
            // Input can arrive between a query edit and dispatch of the next
            // command, before the idle poll has seen the bump.
            let interrupted = self.search.querying() && matches!(job.cmd, Command::Text(_) | Command::Press(_));
            self.release_all();
            if interrupted {
                return Err(Stop::Interrupted);
            }
        }
        self.display = job.epoch;
        match self.search.command(&job.cmd, job.epoch, Instant::now()) {
            Action::Pass => {}
            Action::Consumed => return self.guard(base),
            Action::Resolve(text) => return self.resolve(base, text.trim()),
        }
        match &job.cmd {
            Command::Move { x, y } => self.do_move(base, job.epoch, *x, *y),
            Command::Click { button, count } => self.do_click(base, *button, *count),
            Command::Drag { button } => self.do_drag(base, *button),
            Command::Press(k) => self.do_press(base, k),
            Command::Hold(k) => self.do_hold(base, k),
            Command::Text(t) => self.do_text(base, t),
            Command::Hotkey(name) => self.do_hotkey(base, name),
            Command::Spotlight(_) if !self.ledger.is_empty() => Err(Failure::HeldInput.into()),
            Command::Spotlight(query) => self.begin_query(base, query),
            Command::Scroll { dx, dy } => self.do_scroll(base, *dx, *dy),
            Command::Release => {
                self.release_held(true);
                Ok(())
            }
        }
    }

    fn resolve(&mut self, base: u64, query: &str) -> Step {
        let result =
            if query.is_empty() { Err(SpotlightError::missing()) } else { self.maps.spotlight(query, &|| self.epoch.permits(base)) };
        // Release on interruption, but never mask an operation that may already have run.
        match self.guard(base) {
            Ok(()) => self.search.finish(result.is_ok(), Instant::now()),
            Err(_) if result.as_ref().is_err_and(|e| e.kind == "OUTCOME_UNKNOWN") => {}
            Err(stop) => return Err(stop),
        }
        result.map_err(|e| Failure::Spotlight(e).into())
    }

    /// Puts an input down. It goes in the ledger first, so even if the call never returns (a
    /// panic) the release at the end covers it; if the system refuses it comes back out.
    fn down(&mut self, input: HeldInput) -> Step {
        self.with_ledger(|l| l.down(input));
        let sent = match input {
            HeldInput::Key { key, .. } => self.inject(StepKind::KeyDown, |sink| sink.key(key, true)),
            HeldInput::Char(c) => self.inject(StepKind::KeyDown, |sink| sink.char_key(c, KeyPhase::Down)),
            HeldInput::Button(b) => self.inject(StepKind::ButtonDown, |sink| sink.button(b, true)),
        };
        if let Err(e) = sent {
            self.with_ledger(|l| l.up(input));
            return Err(e.into());
        }
        Ok(())
    }

    /// Asks the maps whether a pointer step may act at `at`. The maps may wait (a paused call), so
    /// the step is guarded before (a release asked for just now goes first, and is never left
    /// queued behind a wait) and again after (real input or a release meanwhile interrupts it).
    fn allow_pointer(&mut self, base: u64, at: ScreenPx) -> Step {
        self.guard(base)?;
        self.maps.allow_pointer(at).map_err(|r| Stop::Failed(Failure::Refused(r)))?;
        self.guard(base)
    }

    /// Asks the maps whether a key step may go to the window that would receive it; as above.
    fn allow_keys(&mut self, base: u64) -> Step {
        self.guard(base)?;
        self.maps.allow_keys().map_err(|r| Stop::Failed(Failure::Refused(r)))?;
        self.guard(base)
    }

    /// Asks about a button or the wheel at the pointer.
    fn allow_here(&mut self, base: u64) -> Step {
        let at = self.pointer()?;
        self.allow_pointer(base, at)
    }

    fn pointer(&mut self) -> Result<ScreenPx, Stop> {
        let now = self.epoch.get();
        if let Some((p, at)) = self.pointer
            && at == now
        {
            return Ok(p);
        }
        let p = self.sink.cursor().ok_or_else(|| Failure::Sink("the pointer position is unknown".to_owned()))?;
        self.pointer = Some((p, now));
        Ok(p)
    }

    // --- Pointer ---------------------------------------------------------------------------

    fn do_move(&mut self, base: u64, epoch: CoordEpoch, x: Coord, y: Coord) -> Step {
        let mapper = self.maps.mapper(epoch).ok_or(Failure::UnknownEpoch(epoch))?;
        // Each axis on its own: `absolute` is a picture pixel, `relative` a delta from the pointer.
        let (rel_x, rel_y) = match (x, y) {
            (Coord::Relative(a), Coord::Relative(b)) => (a, b),
            (Coord::Relative(a), _) => (a, 0.0),
            (_, Coord::Relative(b)) => (0.0, b),
            _ => (0.0, 0.0),
        };
        let delta = match self.cfg.relative {
            RelativeMode::Picture => mapper.delta_to_screen(Picture::Context, rel_x, rel_y),
            RelativeMode::DesktopPoints => desktop_delta_to_screen(DesktopDelta { dx: rel_x, dy: rel_y }, mapper.display()),
        };
        let needs_pointer = matches!(x, Coord::Relative(_)) || matches!(y, Coord::Relative(_));
        let cur = if needs_pointer { self.pointer()? } else { ScreenPx { x: 0, y: 0 } };
        let tx = match x {
            Coord::Absolute(v) => mapper.x_to_screen(Picture::Context, v)?,
            Coord::Relative(_) => cur.x.saturating_add(rounded(delta.0)),
        };
        let ty = match y {
            Coord::Absolute(v) => mapper.y_to_screen(Picture::Context, v)?,
            Coord::Relative(_) => cur.y.saturating_add(rounded(delta.1)),
        };
        // A relative move that leaves the display stops at its edge, like a real pointer.
        let target = mapper.display().clamp(ScreenPx { x: tx, y: ty });
        self.move_pointer(base, target)
    }

    /// Moves to `target`: in one step with no button down, in steps [`Config::step`] apart with one down.
    fn move_pointer(&mut self, base: u64, target: ScreenPx) -> Step {
        let dragging = self.ledger.buttons_down();
        let from = if dragging { Some(self.pointer()?) } else { None };
        if let Some(from) = from {
            // Where the drag ends is asked first: a refused drag does not move part way.
            self.allow_pointer(base, target)?;
            let dist = f64::from((target.x - from.x).abs().max((target.y - from.y).abs()));
            let steps = (dist / self.cfg.drag_step_px.max(1.0)).ceil().clamp(1.0, DRAG_STEPS_MAX);
            // `steps` is a whole number in 1..=DRAG_STEPS_MAX.
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let n = steps as u32;
            for i in 1..=n {
                self.guard(base)?;
                let t = f64::from(i) / f64::from(n);
                let p = if i == n {
                    target
                } else {
                    ScreenPx {
                        x: from.x + rounded(f64::from(target.x - from.x) * t),
                        y: from.y + rounded(f64::from(target.y - from.y) * t),
                    }
                };
                self.allow_pointer(base, p)?;
                self.inject(StepKind::Move, |sink| sink.move_to(p))?;
                self.pointer = Some((p, self.epoch.get()));
                if i < n {
                    self.pace();
                }
            }
            return Ok(());
        }
        self.guard(base)?;
        self.allow_pointer(base, target)?;
        self.inject(StepKind::Move, |sink| sink.move_to(target))?;
        self.pointer = Some((target, self.epoch.get()));
        Ok(())
    }

    fn do_click(&mut self, base: u64, button: Button, count: u8) -> Step {
        for _ in 0..count.max(1) {
            self.guard(base)?;
            self.allow_here(base)?;
            self.down(HeldInput::Button(button))?;
            self.guard(base)?;
            self.inject(StepKind::ButtonUp, |sink| sink.button(button, false))?;
            self.with_ledger(|l| l.up(HeldInput::Button(button)));
        }
        Ok(())
    }

    fn do_drag(&mut self, base: u64, button: Button) -> Step {
        self.guard(base)?;
        if !self.ledger.iter().any(|h| *h == HeldInput::Button(button)) {
            self.allow_here(base)?;
            self.down(HeldInput::Button(button))?;
        }
        Ok(())
    }

    fn do_scroll(&mut self, base: u64, dx: f64, dy: f64) -> Step {
        for (axis, px) in [(Axis::Vertical, dy), (Axis::Horizontal, dx)] {
            if !px.is_finite() {
                return Err(Failure::Sink("the scroll amount is not a number".to_owned()).into());
            }
            let mut left = rounded(px * self.cfg.wheel_per_px);
            let chunk = self.cfg.wheel_chunk.max(1);
            while left != 0 {
                self.guard(base)?;
                let part = left.clamp(-chunk, chunk);
                self.allow_here(base)?;
                self.inject(StepKind::Wheel, |sink| sink.wheel(axis, part))?;
                left -= part;
                if left != 0 {
                    self.pace();
                }
            }
        }
        Ok(())
    }

    // --- Keyboard --------------------------------------------------------------------------

    fn do_press(&mut self, base: u64, key: &KeyRef) -> Step {
        let held = self.ledger.modifiers();
        match key {
            KeyRef::Name(name) => {
                let t = keymap::translate(held, name)?;
                self.tap(base, t)
            }
            KeyRef::Char(c) => {
                // With only Shift (or nothing) held, the layout decides how to type it; with
                // other modifiers it is a shortcut key and goes through the keymap.
                if held.without(Modifier::Shift).is_empty() {
                    self.guard(base)?;
                    self.allow_keys(base)?;
                    Ok(self.inject(StepKind::KeyTap, |sink| sink.char_key(*c, KeyPhase::Tap))?)
                } else {
                    let name = if *c == ' ' { "space".to_owned() } else { c.to_string() };
                    let t = keymap::translate(held, &name)?;
                    self.tap(base, t)
                }
            }
        }
    }

    fn do_hold(&mut self, base: u64, key: &KeyRef) -> Step {
        self.guard(base)?;
        self.allow_keys(base)?;
        match key {
            KeyRef::Name(name) => {
                let (k, modifier) = keymap::single_key(name)?;
                self.down(HeldInput::Key { key: k, modifier })?;
            }
            KeyRef::Char(c) => {
                self.down(HeldInput::Char(*c))?;
            }
        }
        Ok(())
    }

    fn do_hotkey(&mut self, base: u64, name: &str) -> Step {
        if !self.ledger.is_empty() {
            return Err(Failure::HeldInput.into());
        }
        let t = keymap::parse_hotkey(name)?;
        self.tap(base, t)
    }

    fn begin_query(&mut self, base: u64, initial: &str) -> Step {
        self.guard(base)?;
        self.search.begin(self.display, initial, Instant::now());
        self.guard(base)
    }

    fn tap(&mut self, base: u64, t: Translation) -> Step {
        match t {
            Translation::Spotlight => self.begin_query(base, ""),
            Translation::Combos(combos) => combos.iter().try_for_each(|c| self.tap_combo(base, c)),
        }
    }

    /// Taps one combo with exactly its modifiers down: held modifiers it does not want are lifted
    /// for the tap and put back after; ones it wants and nobody holds are pressed and released.
    /// Everything pressed goes in the ledger meanwhile, so an interrupt releases it.
    fn tap_combo(&mut self, base: u64, combo: &Combo) -> Step {
        let held_mods: Vec<Key> = self
            .ledger
            .iter()
            .filter_map(|h| match h {
                HeldInput::Key { key, .. } if MODIFIER_VKS.contains(&key.vk) => Some(*key),
                _ => None,
            })
            .fold(Vec::new(), |mut v, k| {
                if !v.contains(&k) {
                    v.push(k);
                }
                v
            });
        let lift: Vec<Key> = held_mods.iter().copied().filter(|k| !combo.modifiers.contains(k)).collect();
        let press: Vec<Key> = combo.modifiers.iter().copied().filter(|k| !held_mods.contains(k)).collect();
        for k in &lift {
            self.guard(base)?;
            self.inject(StepKind::KeyUp, |sink| sink.key(*k, false))?;
        }
        let tapped = self.press_combo(base, combo, &press);
        if let Err(Stop::Failed(Failure::Refused(_))) = &tapped {
            self.abandon(&press, &lift);
        }
        tapped?;
        // The lifted modifiers go back down only where keys may go now; refused, they stay up.
        if !lift.is_empty()
            && let Err(stop) = self.allow_keys(base)
        {
            self.forget(&lift);
            return Err(stop);
        }
        for k in lift.iter().rev() {
            self.guard(base)?;
            self.inject(StepKind::KeyDown, |sink| sink.key(*k, true))?;
        }
        Ok(())
    }

    /// The combo's own modifiers down, its key tapped, those modifiers up.
    fn press_combo(&mut self, base: u64, combo: &Combo, press: &[Key]) -> Step {
        for k in press {
            self.guard(base)?;
            self.allow_keys(base)?;
            self.down(HeldInput::Key { key: *k, modifier: modifier_of(*k) })?;
        }
        self.guard(base)?;
        self.allow_keys(base)?;
        self.down(HeldInput::Key { key: combo.key, modifier: None })?;
        self.guard(base)?;
        self.inject(StepKind::KeyUp, |sink| sink.key(combo.key, false))?;
        self.with_ledger(|l| l.up(HeldInput::Key { key: combo.key, modifier: None }));
        for k in press.iter().rev() {
            self.guard(base)?;
            self.inject(StepKind::KeyUp, |sink| sink.key(*k, false))?;
            self.with_ledger(|l| l.up(HeldInput::Key { key: *k, modifier: modifier_of(*k) }));
        }
        Ok(())
    }

    /// A combo refused part way: what it pressed goes up, and the held modifiers it lifted are up
    /// now, so they leave the ledger (the model's hold of them has ended).
    fn abandon(&mut self, press: &[Key], lift: &[Key]) {
        for k in press.iter().rev() {
            if self.ledger.key_down(*k) {
                let _ = self.cleanup(|sink| sink.key(*k, false));
                self.with_ledger(|l| l.forget_key(*k));
            }
        }
        self.forget(lift);
    }

    fn forget(&mut self, keys: &[Key]) {
        for k in keys {
            self.with_ledger(|l| l.forget_key(*k));
        }
    }
}

impl<S: InputSink> Drop for Executor<S> {
    /// Whatever ends the executor (shutdown, a panic on its thread), nothing stays down.
    fn drop(&mut self) {
        self.release_all();
    }
}

/// The Mac modifier a chord's Windows modifier key stands for, for the ledger.
fn modifier_of(key: Key) -> Option<Modifier> {
    match key.vk {
        VK_SHIFT => Some(Modifier::Shift),
        VK_CONTROL => Some(Modifier::Ctrl),
        VK_MENU => Some(Modifier::Option),
        _ => None,
    }
}

/// Rounds to the nearest whole number, saturating.
fn rounded(v: f64) -> i32 {
    // `as` saturates for out-of-range floats and maps NaN to 0, which is what is wanted here.
    #[allow(clippy::cast_possible_truncation)]
    {
        v.round() as i32
    }
}
