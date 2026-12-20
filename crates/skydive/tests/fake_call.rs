//! M1: a call through the facade to the fake Skydive server on loopback. The host draws its own
//! pictures (encoded with `OpenH264`, STIME first), the instructions go as the first message, the
//! model presses `a`, and the host's own input sink receives it.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use portos_testkit::skydive::{FakeSkydive, Script};
use skydive::{Button, Config, Credentials, Frame, InputError, InputSink, Key, Size};

const LIMIT: Duration = Duration::from_secs(30);

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<String>>>);

impl Log {
    fn has(&self, what: &str) -> bool {
        self.0.lock().unwrap().iter().any(|e| e == what)
    }
}

impl InputSink for Log {
    fn pointer(&mut self, x: u32, y: u32) -> Result<(), InputError> {
        self.0.lock().unwrap().push(format!("pointer {x},{y}"));
        Ok(())
    }
    fn button(&mut self, b: Button, down: bool) -> Result<(), InputError> {
        self.0.lock().unwrap().push(format!("button {b:?} {down}"));
        Ok(())
    }
    fn wheel(&mut self, dx: i32, dy: i32) -> Result<(), InputError> {
        self.0.lock().unwrap().push(format!("wheel {dx},{dy}"));
        Ok(())
    }
    fn key(&mut self, k: Key, down: bool) -> Result<(), InputError> {
        self.0.lock().unwrap().push(format!("key {:#x} {down}", k.vk()));
        Ok(())
    }
    fn text(&mut self, t: &str) -> Result<(), InputError> {
        self.0.lock().unwrap().push(format!("text {t}"));
        Ok(())
    }
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + LIMIT;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(5)); // a poll interval inside a deadline loop
    }
}

#[test]
fn the_model_presses_a_key_on_the_hosts_sink() {
    let fake = FakeSkydive::start(Script::press_a());
    let (surface, frames) = skydive::surface(Size::new(640, 360));
    let drawing = Arc::new(AtomicBool::new(true));
    let painter = {
        let drawing = drawing.clone();
        thread::spawn(move || {
            let mut shade = 0u8;
            while drawing.load(Ordering::Acquire) {
                shade = shade.wrapping_add(3);
                let px: Vec<u8> = [shade, 80, 160, 255].iter().copied().cycle().take(640 * 360 * 4).collect();
                frames.push(Frame::Rgba { width: 640, height: 360, stride: 640 * 4, pixels: &px });
                thread::sleep(Duration::from_millis(20)); // the host's own drawing pace
            }
        })
    };
    let log = Log::default();
    let config = Config::builder()
        .surface(surface)
        .input(log.clone())
        .instructions("Press the letter a.")
        .credentials(Credentials::Fake)
        .endpoint(fake.endpoint())
        .loopback()
        .connect_timeout(LIMIT)
        .build()
        .unwrap();

    let mut call = skydive::start(config).unwrap();
    wait_until("the instructions at the server", || fake.received().iter().any(|m| m["type"] == "input.text.append"));
    let text = fake.received().into_iter().find(|m| m["type"] == "input.text.append").unwrap();
    assert_eq!(text["text"], "Press the letter a.");

    wait_until("the key on the host's sink", || log.has("key 0x41 true") || log.has("text a"));
    wait_until("the results at the server", || fake.received().iter().any(|m| m["type"] == "computer.command.results"));
    assert!(fake.video_frames().iter().any(|f| f.stime.is_some()), "the pictures carry STIME");
    assert!(fake.video_frames().iter().any(|f| f.idr), "a keyframe arrived");

    let mut events = Vec::new();
    call.poll_events(&mut events);
    assert!(events.contains(&skydive::Event::Open), "{events:?}");

    let report = call.end();
    assert_eq!(report.reason.as_deref(), Some("user_stop"), "{report:?}");
    assert!(report.frames_sent > 0, "{report:?}");
    drawing.store(false, Ordering::Release);
    painter.join().unwrap();
}

#[test]
fn a_call_to_nowhere_fails_with_a_typed_error() {
    let (surface, _frames) = skydive::surface(Size::new(640, 360));
    let config = Config::builder()
        .surface(surface)
        .input(Log::default())
        .credentials(Credentials::Fake)
        .endpoint("http://127.0.0.1:9/realtime")
        .loopback()
        .connect_timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let e = skydive::start(config).map(drop).unwrap_err();
    assert!(matches!(e.kind, skydive::ErrorKind::Unavailable | skydive::ErrorKind::Transport), "{e:?}");
}
