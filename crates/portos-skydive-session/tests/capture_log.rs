//! I13: what the real capture lane logs (wire Task 18), with the worker's own filter at
//! `RUST_LOG=trace`: its warnings once per change, a failure and its rebuilds, a display change,
//! as counts and error kinds, never a token, account id or session id. On the fake pipeline
//! (`edge::capture::fake`), offline. Its own binary: the subscriber is the process's.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::significant_drop_tightening)]

use std::io::Write;
use std::sync::{Arc, Mutex};

use portos_skydive_core::input::InputKind;
use portos_skydive_media::MediaWarnings;
use portos_skydive_session::edge::capture::fake::{Script, started};
use portos_testkit::skydive::FAKE_SECRETS;
use tracing_subscriber::util::SubscriberInitExt;

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn the_lane_logs_its_warnings_once_and_no_secret() {
    let capture = Capture::default();
    let writer = capture.clone();
    let spec = portos_skydive_transport::log::spec_from(None, Some("trace".into()));
    portos_skydive_transport::log::subscriber(&spec, move || writer.clone()).try_init().unwrap();

    let mut rig = started(Script { warnings: MediaWarnings { dpi_unaware: true, keyframe_give_ups: 0 }, ..Script::default() });
    rig.until("marks", |r| r.marks().len() >= 3);
    rig.script().warnings.keyframe_give_ups = 2;
    rig.until("more marks", |r| r.marks().len() >= 6);
    {
        let mut s = rig.script();
        (s.display, s.epoch) = ((2560, 1440), 2);
    }
    rig.until("the display change", |r| r.position(|k| matches!(k, InputKind::DisplayEpoch(_))).is_some());
    {
        let mut s = rig.script();
        (s.fail, s.build_failures) = (true, 1); // fails, and so does its first rebuild
    }
    rig.until("the restart", |r| r.stats().restarts == 1 && r.marks().len() >= 12);
    rig.finish();

    let text = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    assert_eq!(text.matches("not per-monitor DPI aware").count(), 1, "once: {text}");
    assert_eq!(text.matches("stopped asking").count(), 1, "the give-ups once, and a new pipeline's 0 is no change: {text}");
    assert!(text.contains("(2 times this call)"), "{text}");
    // The rebuilt pipeline shows the same display: no second change.
    assert_eq!(text.matches("the display changed").count(), 1, "{text}");
    for line in ["screen capture failed", "could not restart", "screen capture restarted"] {
        assert_eq!(text.matches(line).count(), 1, "{line:?} once: {text}");
    }
    for secret in FAKE_SECRETS {
        assert!(!text.contains(secret), "a secret was logged");
    }
    assert!(!text.to_ascii_lowercase().contains("bearer"), "an authorization header was logged");
}
