#![allow(clippy::unwrap_used)] // The fake must grant the first probe.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Probe([u8; 2]),
    Register(Target),
    Drop(Target),
}

#[derive(Clone, Default)]
struct Fake {
    calls: Rc<RefCell<Vec<Action>>>,
    failure: Cell<Option<HotkeyError>>,
}

struct Lease(Target, Fake);

impl Drop for Lease {
    fn drop(&mut self) {
        self.1.calls.borrow_mut().push(Action::Drop(self.0));
    }
}

impl HotkeyRegistrar for Fake {
    type Lease = Lease;

    fn probe(&self, binding: [u8; 2]) -> Result<(), HotkeyError> {
        self.calls.borrow_mut().push(Action::Probe(binding));
        self.failure.get().map_or(Ok(()), Err)
    }
    fn register(&self, target: Target, _press: impl Fn(ShortcutPress) + 'static) -> Result<Self::Lease, HotkeyError> {
        self.calls.borrow_mut().push(Action::Register(target));
        self.failure.get().map_or_else(|| Ok(Lease(target, self.clone())), Err)
    }
}

#[test]
fn registration_follows_the_binding_worker_and_window_lifetime() {
    use Action::{Drop, Register};

    let mut hotkey = Hotkey::<Fake>::default();
    let calls = hotkey.registrar.calls.clone();
    let first = (7, [3, b'W']);
    let second = (7, [3, b'K']);
    let next_worker = (8, second.1);
    assert_eq!(hotkey.follow(Some(first), |_| {}), Some(Ok(())));
    assert_eq!(hotkey.follow(Some(first), |_| {}), Some(Ok(())));
    assert!(hotkey.owns(first));
    hotkey.follow(Some(second), |_| {});
    hotkey.follow(Some(next_worker), |_| {});
    assert!(!hotkey.owns(first));
    hotkey.follow(None, |_| {});
    assert!(!hotkey.owns(next_worker));
    hotkey.follow(Some(next_worker), |_| {});
    drop(hotkey);
    assert_eq!(
        *calls.borrow(),
        [
            Register(first),
            Drop(first),
            Register(second),
            Drop(second),
            Register(next_worker),
            Drop(next_worker),
            Register(next_worker),
            Drop(next_worker)
        ]
    );
}

#[test]
fn registration_can_fail_after_a_successful_probe() {
    let mut hotkey = Hotkey::<Fake>::default();
    let target = (7, [3, b'W']);
    let conflict = HotkeyError { code: 1409, conflict: true };
    hotkey.registrar.probe(target.1).unwrap();
    hotkey.registrar.failure.set(Some(conflict));
    assert_eq!(hotkey.follow(Some(target), |_| {}), Some(Err(conflict)));
    assert_eq!(hotkey.follow(Some(target), |_| {}), Some(Err(conflict)));
    assert!(!hotkey.owns(target));
    assert_eq!(*hotkey.registrar.calls.borrow(), [Action::Probe(target.1), Action::Register(target)]);
}
