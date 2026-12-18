//! The pointer dead zone (core spec §5.2), through the fake hooks, the hooks lane and the Guard:
//! jitter of a few pixels, and moves with no change, never open a pointer stretch; a real move
//! does; our injected moves shift the anchor; clicks and keys are unaffected; 0 is the old rule.

use portos_skydive_input::classify::Button as HookButton;
use portos_skydive_input::deadzone::DeadZone;

use super::*;

/// 8 logical px at 144 dpi: a radius of 12 physical px.
const DPI: u32 = 144;
const RADIUS_PX: u32 = 8;
const HOME: Point = Point::new(500, 500);
/// Offsets of 0 to 3 px, the sizes of a resting hand or sensor noise, and no change at all.
const JITTER: [(i32, i32); 8] = [(1, 0), (0, 0), (-2, 1), (3, -3), (0, 2), (-3, 0), (2, 2), (0, 0)];
/// About five seconds of 60 Hz frames.
const FRAMES: usize = 300;

fn dead_zone(radius: u32) -> Guarded {
    let mut zone = DeadZone::new(radius, DPI);
    zone.seed(HOME);
    let (sink, log) = FakeSink::new(ScreenPx { x: 100, y: 100 });
    rig_with(QuietPeriods::default(), sink, log, FakeHooks::with_deadzone(zone))
}

fn at(base: Point, (dx, dy): (i32, i32)) -> Point {
    Point::new(base.x + dx, base.y + dy)
}

impl Guarded {
    fn jitter_for_seconds(&mut self, base: Point) {
        for frame in 0..FRAMES {
            for step in JITTER {
                assert!(self.phys.event_at(HookEvent::MouseMove, Some(at(base, step))));
            }
            assert_eq!(scopes(&self.frame_after()), NONE, "frame {frame}: jitter is not input");
        }
    }

    /// The fake hooks stamp positioned events with the real time; moves the hand-driven clock past
    /// it first, so the frame is newer than every event sent before it, however slow the machine.
    fn frame_after(&mut self) -> Vec<InputNack> {
        let real = u64::try_from(self.origin.elapsed().as_nanos()).unwrap_or(u64::MAX);
        self.r.clock.set(START.saturating_add_ns(real.saturating_add(MS)));
        self.frame()
    }

    fn ignored(&self) -> u64 {
        let slot = self.slot.lock().unwrap();
        (slot.as_ref().unwrap().0.stats_reader())().deadzone
    }
}

#[test]
fn jitter_and_still_moves_never_open_a_pointer_stretch_but_a_real_move_does() {
    let mut g = dead_zone(RADIUS_PX);
    g.jitter_for_seconds(HOME);
    assert_eq!(g.ignored(), u64::try_from(FRAMES * JITTER.len()).unwrap(), "every jitter move counted as ignored");
    assert!(g.phys.event_at(HookEvent::MouseMove, Some(at(HOME, (20, 0)))));
    assert_eq!(scopes(&g.frame_after()), [NackScope::Pointer], "a 20 px move is the user's");
    assert_eq!(scopes(&g.frame_after()), NONE);
    // Jitter around where the real move left the cursor is still nobody's input.
    g.jitter_for_seconds(Point::new(HOME.x + 20, HOME.y));
    g.finish();
}

#[test]
fn an_injected_move_shifts_the_anchor_so_jitter_after_it_is_not_input() {
    let mut g = dead_zone(RADIUS_PX);
    let moved = Point::new(900, 300);
    assert!(g.phys.injected(moved), "our own move is never input");
    assert_eq!(scopes(&g.frame_after()), NONE);
    for frame in 0..FRAMES {
        assert!(g.phys.event_at(HookEvent::MouseMove, Some(at(moved, (2, 0)))));
        assert_eq!(scopes(&g.frame_after()), NONE, "frame {frame}: 2 px from where we put the cursor");
    }
    g.finish();
}

#[test]
fn clicks_wheels_and_keys_count_inside_the_dead_zone() {
    let mut g = dead_zone(RADIUS_PX);
    assert!(g.phys.event_at(HookEvent::ButtonDown(HookButton(0)), Some(HOME)));
    assert!(g.phys.event_at(HookEvent::ButtonUp(HookButton(0)), Some(HOME)));
    assert_eq!(scopes(&g.frame_after()), [NackScope::All], "a click with no movement");
    assert!(g.phys.event_at(HookEvent::Wheel, Some(HOME)));
    assert_eq!(scopes(&g.frame_after()), [NackScope::All], "a wheel step");
    assert!(g.phys.event(HookEvent::KeyDown(b'A')));
    assert!(g.phys.event(HookEvent::KeyUp(b'A')));
    assert_eq!(scopes(&g.frame_after()), [NackScope::Keyboard], "a key");
    assert_eq!(g.ignored(), 0);
    g.finish();
}

#[test]
fn a_zero_dead_zone_counts_every_move_even_one_with_no_change() {
    let mut g = dead_zone(0);
    for step in [(0, 0), (1, 0), (0, 0)] {
        assert!(g.phys.event_at(HookEvent::MouseMove, Some(at(HOME, step))));
        assert_eq!(scopes(&g.frame_after()), [NackScope::Pointer], "{step:?}");
        assert_eq!(scopes(&g.frame_after()), NONE);
    }
    assert_eq!(g.ignored(), 0);
    g.finish();
}
