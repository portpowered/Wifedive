//! Exercise the shipped avatar and its real audio graph with a fake microphone
//! and a scripted worker socket. No external voice service or device is used.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::time::{Duration, Instant};

use portos_agent::avatar::{AvatarRequest, AvatarServer, CallText, Frame};
use portos_testkit::browser::{self, Browser};
use serde_json::json;
use tokio::sync::mpsc;

#[test]
fn pcm_voice_streams_audio_text_and_interruptions_only_while_connected() {
    let Some(exe) = browser::find_or_skip("pcm_voice") else { return };
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (tx, mut rx) = mpsc::channel(16);
    let server = runtime.block_on(AvatarServer::start(0, None, None, None, tx)).unwrap();
    server.publish(Frame {
        state: "listening".into(),
        voice: true,
        pcm: true,
        camera: true, // even with this on a PCM call must request only audio
        session: Some("s-1".into()),
        call_text: Some(CallText { id: 5, text: "Hello".into() }),
        ..Frame::default()
    });
    let dir = tempfile::tempdir().unwrap();
    // As in the avatar, call_wav is a Windows option. On macOS Chrome's
    // sandbox cannot read a test WAV. Its built-in fake mic produces tones.
    let args = if cfg!(windows) {
        let wav = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../droid-sound/testdata/words.wav");
        vec![format!("--use-file-for-fake-audio-capture={}", wav.display()).into()]
    } else {
        Vec::new()
    };
    let browser = Browser::launch(&exe, &dir.path().join("profile"), &dir.path().join("browser.log"), &args);
    let mut page = browser.page();
    page.open_with(include_str!("pcm.test.js"), &server.url()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let result = page.eval("window.pcmResult || null").unwrap_or_default();
        if !result.is_null() {
            assert_eq!(result, json!("passed"));
            break;
        }
        assert!(Instant::now() < deadline, "no PCM result: {:?}", page.eval("document.getElementById('problem').textContent"));
        std::thread::yield_now();
    }
    runtime.block_on(async {
        let until = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            if let AvatarRequest::StreamEnded(id) = tokio::time::timeout_at(until, rx.recv()).await.unwrap().unwrap() {
                assert_eq!(id, "s-1");
                break;
            }
        }
    });
    for session in ["s-2", "s-3", "s-4"] {
        let camera = session == "s-4";
        server.publish(Frame {
            state: "listening".into(),
            voice: true,
            pcm: true,
            camera,
            session: Some(session.into()),
            ..Frame::default()
        });
        if camera {
            assert_eq!(page.eval("window.readyForSnapshot()").unwrap(), "ready");
            let image = runtime.block_on(server.camera().look(portos_agent::avatar::LOOK_TIMEOUT)).unwrap();
            assert!(image.starts_with(&[0xff, 0xd8]) && image.len() <= portos_agent::avatar::MAX_PICTURE);
        }
        let result = page.eval(&format!("window.testPcmClose('{session}')")).unwrap();
        assert_eq!(result, json!("passed"));
    }
}
