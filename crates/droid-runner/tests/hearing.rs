//! What the model hears: the device's microphone, unless that is turned off.
//! What reaches the model of it is in `binary.rs`, over real calls.

#![allow(clippy::unwrap_used, clippy::panic)]

mod support;

use std::time::Duration;

use droid_devices::DeviceDriver as _;
use droid_model::{Button, CallSetup, Frame, InputError, InputSink, Key, Model as _, Size, SkydiveAccess, SkydiveModel, Stop};
use droid_runner::serve::hearing::Hearing;
use portos_testkit::droid::ScriptedDevice;
use portos_testkit::skydive::{FakeSkydive, Script};
use support::{Plan, Rig, until};

const BLOCK: [i16; 960] = [1000; 960];
const HEARS: &str = "you hear what your microphone hears";

/// A run that is ready, with a device that drives or not.
fn run(drives: bool, microphone: bool) -> Rig {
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
fn a_camera_and_a_robot_that_drives_are_heard_unless_that_is_turned_off() {
    for drives in [false, true] {
        assert!(heard(&run(drives, Plan::default().microphone)), "on by default: drives {drives}");
        assert!(!heard(&run(drives, false)), "off: drives {drives}");
    }
}

#[test]
fn a_camera_and_a_call_opened_again_are_joined_again() {
    let rig = run(false, true);
    rig.device.freeze();
    rig.pass_until("the camera to be opened again", || rig.device.opened().0 == 2);
    until("the new camera session to be heard", || rig.device.hear(&BLOCK));

    rig.model.drop_call("scripted");
    rig.pass_until("another call", || rig.model.calls() == 2 && rig.model.in_call());
    assert!(heard(&rig));
}

/// Takes whatever the model does.
struct Ignored;

impl InputSink for Ignored {
    fn pointer(&mut self, _: u32, _: u32) -> Result<(), InputError> {
        Ok(())
    }
    fn button(&mut self, _: Button, _: bool) -> Result<(), InputError> {
        Ok(())
    }
    fn wheel(&mut self, _: i32, _: i32) -> Result<(), InputError> {
        Ok(())
    }
    fn key(&mut self, _: Key, _: bool) -> Result<(), InputError> {
        Ok(())
    }
    fn text(&mut self, _: &str) -> Result<(), InputError> {
        Ok(())
    }
}

#[test]
fn each_call_gets_the_sound_that_comes_while_it_is_the_last_one() {
    let device = ScriptedDevice::new();
    device.drives(false);
    let mut hearing = Hearing::new(true, None);
    hearing.listen(device.open().unwrap().as_ref());
    // Not silence, which is a packet of a few bytes.
    let wave: Vec<i16> = (0..960).map(|i| (i % 120) * 100).collect();
    for call in ["the first call", "the second call"] {
        let fake = FakeSkydive::start(Script::press_a());
        let model = SkydiveModel::new(SkydiveAccess::Loopback { endpoint: fake.endpoint(), address: std::net::Ipv4Addr::LOCALHOST.into() });
        let (surface, frames) = droid_model::surface(Size::new(320, 192));
        let pixels = vec![90; 320 * 192 * 4];
        frames.push(Frame::Rgba { width: 320, height: 192, stride: 320 * 4, pixels: &pixels });
        let setup = CallSetup {
            surface,
            hears: hearing.for_call(),
            input: Box::new(Ignored),
            writes: None,
            sent: None,
            speaker: None,
            end_call: None,
            voice_device: None,
            greeting: None,
            instructions: "press a".into(),
            effort: None,
            memory: None,
            stop: Stop::new(),
        };
        let open = model.start(setup).unwrap();
        until(call, || {
            assert!(device.hear(&wave));
            std::thread::sleep(Duration::from_millis(20)); // the microphone's pace
            fake.audio().iter().filter(|p| p.len > 50).count() >= 5
        });
        open.end();
    }
}

#[test]
fn a_device_that_is_let_go_is_not_heard_while_it_is_being_closed() {
    let device = ScriptedDevice::new();
    device.drives(false);
    let mut hearing = Hearing::new(true, None);
    hearing.listen(device.open().unwrap().as_ref());
    let closing = hearing.stop().unwrap();
    let _ = device.hear(&BLOCK);
    until("the microphone's thread to leave", || !device.hear(&BLOCK));
    assert_eq!(closing.stats().passed, 0);
}

#[test]
fn nobody_listens_after_the_run() {
    let mut rig = run(false, true);
    rig.stop.stop();
    rig.exit();
    assert!(!rig.device.hear(&BLOCK));
}
