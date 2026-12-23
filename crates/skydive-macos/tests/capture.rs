//! The real ScreenCaptureKit, on a Mac. Which test runs depends on Screen Recording: with the
//! grant, one frame of the main display is captured; without it (CI runners have none), capture is
//! refused with the System Settings path and the other test says why it skipped.

#![cfg(target_os = "macos")]

use std::sync::mpsc;
use std::time::Duration;

use skydive_macos::{Capture, CaptureError, displays, screen_recording_granted};

#[test]
fn one_frame_of_the_main_display_when_screen_recording_is_granted() {
    if !screen_recording_granted() {
        eprintln!("skipped: Screen Recording is not granted to this test process (System Settings > Privacy & Security)");
        return;
    }
    let all = displays().unwrap();
    let main = all.iter().find(|d| d.main).expect("a main display");
    assert!(main.width >= 64 && main.height >= 64, "{main:?}");
    let (tx, rx) = mpsc::sync_channel(1);
    let capture = Capture::start(main, 320, 200, move |f| {
        let _ = tx.try_send((f.width, f.height, f.stride, f.pixels.len()));
    })
    .unwrap();
    let (width, height, stride, len) = rx.recv_timeout(Duration::from_secs(10)).expect("a first picture within 10 s");
    assert_eq!((width, height), (320, 200));
    assert!(stride >= 320 * 4, "stride {stride}");
    assert_eq!(Some(len), skydive_macos::bgra_len(width, height, stride));
    let (pictures, failures) = capture.counts();
    assert!(pictures >= 1 && failures == 0, "{pictures} pictures, {failures} failures");
    assert_eq!(capture.stopped(), None);
    drop(capture);
}

#[test]
fn without_screen_recording_capture_is_refused_with_the_settings_path() {
    if screen_recording_granted() {
        eprintln!("skipped: Screen Recording is granted, so there is no refusal to check");
        return;
    }
    let refused = displays().unwrap_err();
    assert!(matches!(refused, CaptureError::NotGranted { .. }), "{refused:?}");
    assert!(refused.to_string().contains("in System Settings > Privacy & Security"), "{refused}");
    assert_eq!(refused.reason(), "screen_recording_not_granted");
    let display = skydive_macos::Display { id: 1, width: 640, height: 480, main: true };
    assert!(matches!(Capture::start(&display, 320, 240, |_| {}), Err(CaptureError::NotGranted { .. })));
}
