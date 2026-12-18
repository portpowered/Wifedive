use portos_skydive_core::time::{ClockMap, NtpMs};

use super::*;
use crate::edge::ManualClock;

fn clock() -> (Arc<ManualClock>, Arc<dyn LoopClock>) {
    let c = Arc::new(ManualClock::new(MonoTime(1_000), ClockMap { mono0: MonoTime(0), ntp0: NtpMs(0) }));
    let d: Arc<dyn LoopClock> = Arc::clone(&c) as Arc<dyn LoopClock>;
    (c, d)
}

fn all<T>(rx: &mut RingRx<T>) -> Vec<Stamped<T>> {
    std::iter::from_fn(|| rx.try_next()).collect()
}

#[test]
fn a_full_fail_ring_hands_the_item_back_and_stamps_what_it_took() {
    let (c, d) = clock();
    let (tx, mut rx) = InRing::new(2, 0, Policy::Fail, d);
    tx.send('a').unwrap();
    c.advance(5);
    tx.send('b').unwrap();
    assert_eq!(tx.send('c'), Err(SendError::Full('c')));
    let got = all(&mut rx);
    assert_eq!(got, [Stamped { stamp: MonoTime(1_000), seq: 0, item: 'a' }, Stamped { stamp: MonoTime(1_005), seq: 1, item: 'b' }]);
    assert_eq!(rx.stats(), RingStats { sent: 2, dropped: 0, refused: 1, high_water: 2 });
    assert_eq!(rx.queued(), 0);
    tx.send_at(MonoTime(7), 'd').unwrap();
    assert_eq!(rx.try_next().map(|s| (s.stamp, s.seq)), Some((MonoTime(7), 3)), "an earlier stamp is kept; seqs never repeat");
}

#[test]
fn the_reserve_is_only_for_the_last_word() {
    let (_c, d) = clock();
    let (tx, mut rx) = InRing::new(1, 1, Policy::Fail, d);
    tx.send(1).unwrap();
    assert_eq!(tx.send(2), Err(SendError::Full(2)));
    tx.send_last(3).unwrap();
    assert_eq!(tx.send_last(4), Err(SendError::Full(4)));
    assert_eq!(all(&mut rx).into_iter().map(|s| s.item).collect::<Vec<_>>(), [1, 3]);
}

#[test]
fn drop_oldest_keeps_the_newest() {
    let (_c, d) = clock();
    let (tx, mut rx) = InRing::new(2, 0, Policy::DropOldest { spare: never }, d);
    for i in 1..=4 {
        tx.send(i).unwrap();
    }
    assert_eq!(all(&mut rx).into_iter().map(|s| s.item).collect::<Vec<_>>(), [3, 4]);
    assert_eq!((rx.stats().dropped, rx.stats().high_water), (2, 2));
}

#[allow(clippy::trivially_copy_pass_by_ref)] // the policy's predicate takes `&T`
const fn never(_: &u32) -> bool {
    false
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_zero(n: &u32) -> bool {
    *n == 0
}

#[test]
fn drop_oldest_spares_what_it_is_told_to() {
    let (_c, d) = clock();
    let (tx, mut rx) = InRing::new(3, 0, Policy::DropOldest { spare: is_zero }, d);
    for i in [0, 1, 2, 3, 4] {
        tx.send(i).unwrap();
    }
    let got: Vec<(u32, u32)> = all(&mut rx).into_iter().map(|s| (s.seq, s.item)).collect();
    // 1 and 2 went; 0 kept its seq (the loop sorts by stamp) and outlived both.
    assert_eq!(got, [(0, 0), (3, 3), (4, 4)]);
    assert_eq!(rx.stats().dropped, 2);

    // A ring of nothing but spared items drops the newcomer.
    let (_c, d) = clock();
    let (tx, mut rx) = InRing::new(2, 0, Policy::DropOldest { spare: is_zero }, d);
    for i in [0, 0, 5] {
        tx.send(i).unwrap();
    }
    assert_eq!(all(&mut rx).into_iter().map(|s| s.item).collect::<Vec<_>>(), [0, 0]);
    assert_eq!(rx.stats().dropped, 1);
}

#[test]
fn the_capture_ring_spares_display_epochs() {
    use portos_skydive_core::ids::{Epoch, FrameSeq};
    use portos_skydive_core::input::{CaptureMark, DisplayEpoch};
    use portos_skydive_core::time::{MonoTime, NtpMs};
    let (_c, d) = clock();
    let (tx, mut rx) = Rings::new(&d);
    let at = MonoTime(1);
    let display = InputKind::DisplayEpoch(DisplayEpoch(Epoch(1)));
    tx.capture.send(display).unwrap();
    for n in 0..u64::try_from(2 * cap::CAPTURE).unwrap() {
        let m = CaptureMark { seq: FrameSeq(n), ntp: NtpMs(n), mono: at, epoch: Epoch(0), inspect: false };
        tx.capture.send(InputKind::CaptureMark(m)).unwrap();
    }
    let items: Vec<InputKind> = all(&mut rx.capture).into_iter().map(|s| s.item).collect();
    assert_eq!(items.len(), cap::CAPTURE);
    assert!(items.contains(&display), "the display epoch survived {} marks", 2 * cap::CAPTURE);
}

#[allow(clippy::trivially_copy_pass_by_ref)] // the policy's key takes `&T`
fn even(n: &u32) -> Option<usize> {
    n.is_multiple_of(2).then_some(0)
}

#[test]
fn coalesce_keeps_the_first_and_the_newest_per_key_and_refuses_keyless_items() {
    let (_c, d) = clock();
    let (tx, mut rx) = InRing::new(1, 0, Policy::Coalesce { key: even, keys: 1 }, d);
    tx.send(1).unwrap();
    for n in [2, 4, 6, 8] {
        tx.send(n).unwrap();
    }
    assert_eq!(tx.send(5), Err(SendError::Full(5)), "an edge is never dropped silently");
    // The first that did not fit (the guard's `since`) and the newest (its `latest`).
    assert_eq!(all(&mut rx).into_iter().map(|s| s.item).collect::<Vec<_>>(), [1, 2, 8]);
    assert_eq!(rx.stats(), RingStats { sent: 5, dropped: 2, refused: 1, high_water: 1 });
}

#[test]
fn the_first_motion_survives_contention_on_empty_slots() {
    let (_c, d) = clock();
    let (tx, mut rx) = InRing::new(1, 0, Policy::Coalesce { key: even, keys: 1 }, d);
    let latest = tx.shared.aside[0].latest.lock().unwrap();
    tx.send(2).unwrap();
    assert_eq!(rx.try_next().map(|s| s.item), Some(2));
    drop(latest);
    assert_eq!(rx.stats().dropped, 0);
}

#[test]
fn hooks_coalesce_motion_per_scope_only() {
    use portos_skydive_core::input::{PhysicalInput, PhysicalKind, Scope};
    let p = |scope, kind| InputKind::Physical(PhysicalInput { scope, kind, at: MonoTime(0) });
    assert_eq!(motion_scope(&p(Scope::Pointer, PhysicalKind::Motion)), Some(0));
    assert_eq!(motion_scope(&p(Scope::Keyboard, PhysicalKind::Motion)), Some(1));
    assert_eq!(motion_scope(&p(Scope::All, PhysicalKind::Motion)), Some(2));
    assert_eq!(motion_scope(&p(Scope::Keyboard, PhysicalKind::Down)), None);
    assert_eq!(motion_scope(&p(Scope::All, PhysicalKind::Down)), None);
    assert_eq!(motion_scope(&p(Scope::All, PhysicalKind::Up)), None);
    assert_eq!(motion_scope(&InputKind::ReviewContinue(1)), None);
}

#[test]
fn a_ring_whose_senders_are_gone_says_so() {
    let (_c, d) = clock();
    let (tx, mut rx) = InRing::new(2, 0, Policy::Fail, d);
    tx.send(1).unwrap();
    drop(tx);
    assert_eq!(rx.try_next().map(|s| s.item), Some(1));
    assert!(!rx.is_disconnected());
    assert!(rx.try_next().is_none());
    assert!(rx.is_disconnected());
}

#[test]
fn senders_see_that_the_loop_is_gone() {
    let (_c, d) = clock();
    for policy in [Policy::Fail, Policy::DropOldest { spare: never }, Policy::Coalesce { key: even, keys: 1 }] {
        let (tx, rx) = InRing::new(1, 1, policy, Arc::clone(&d));
        let other = tx.clone();
        assert!(!tx.is_disconnected());
        drop(rx);
        assert!(other.is_disconnected());
        assert_eq!(tx.send(2), Err(SendError::Disconnected(2)));
        assert_eq!(tx.send_last(4), Err(SendError::Disconnected(4)));
        assert_eq!(tx.send(4).map_err(SendError::into_inner), Err(4));
    }
}

#[test]
fn every_ring_has_its_spec_size() {
    let (_c, d) = clock();
    let (tx, rx) = Rings::new(&d);
    for _ in 0..cap::UI {
        tx.ui.send(UiIn::Stop).unwrap();
    }
    assert_eq!(tx.ui.send(UiIn::Hangup), Err(SendError::Full(UiIn::Hangup)));
    assert_eq!(rx.stats()[6].high_water, cap::UI);
    assert_eq!(rx.ui.queued(), cap::UI);
}
