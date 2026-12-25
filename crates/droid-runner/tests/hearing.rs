//! What the model hears: the device's microphone, by default when the device stays where it is.
//! What reaches the model of it is in `binary.rs`, over real calls.

#![allow(clippy::unwrap_used, clippy::panic)]

mod support;

use support::{Plan, Rig, SECOND, until};

const BLOCK: [i16; 960] = [1000; 960];
const HEARS: &str = "You hear what the device's microphone hears";

/// A run that is ready, with a device that drives or not.
fn run(drives: bool, microphone: Option<bool>) -> Rig {
    let rig = Rig::start(&Plan { microphone, ..Plan::default() }, |rig| rig.device.drives(drives));
    rig.ready();
    rig
}

fn heard(rig: &Rig) -> bool {
    let listens = rig.device.hear(&BLOCK);
    assert_eq!(rig.model.hears(), listens, "the call has ears when the device is listened to");
    assert_eq!(rig.told(HEARS), listens, "the model knows whether it hears");
    listens
}

#[test]
fn a_camera_is_heard_and_a_robot_that_drives_is_not_unless_that_is_set() {
    assert!(heard(&run(false, None)));
    assert!(!heard(&run(true, None)));
    assert!(!heard(&run(false, Some(false))));
    assert!(heard(&run(true, Some(true))));
}

#[test]
fn a_camera_and_a_call_opened_again_are_joined_again() {
    let rig = run(false, None);
    rig.device.freeze();
    rig.pass_until("the camera to be opened again", || rig.device.opened().0 == 2);
    rig.pass(SECOND);
    until("the new camera session to be heard", || heard(&rig));

    rig.model.drop_call("scripted");
    rig.pass_until("another call", || rig.model.calls() == 2 && rig.model.in_call());
    assert!(heard(&rig));
}

#[test]
fn nobody_listens_after_the_run() {
    let mut rig = run(false, None);
    rig.stop.stop();
    rig.exit();
    assert!(!rig.device.hear(&BLOCK));
}
