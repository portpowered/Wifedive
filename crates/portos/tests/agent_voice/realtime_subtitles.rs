use super::*;

pub(super) const CAMERA_FINISHED: &str = "probe.camera-finished";

fn camera_probe() -> String {
    let source = std::str::from_utf8(portos_agent::avatar::SCRIPT).unwrap().replace("\r\n", "\n");
    let substitutions = [
        ("        sendFrame(c);", "        window.__probeCameraFrame(c, sendFrame);"),
        ("  async function sendFrame(c) {", "  async function sendFrame(c, nowAtThrottle) {"),
        ("    const now = performance.now();\n    if (now - c.lastFrame", "    const now = nowAtThrottle();\n    if (now - c.lastFrame"),
    ];
    let source = substitutions.into_iter().fold(source, |source, (original, instrumented)| {
        assert_eq!(source.matches(original).count(), 1, "the avatar camera probe must instrument {original}");
        source.replace(original, instrumented)
    });
    format!("{}({});", include_str!("camera_probe.js"), json!(source))
}

pub(super) fn check_peer_gates(codex: &Path, probe: &Value, script_ended: bool, gesture: bool) {
    let log = std::fs::read_to_string(codex.join(realtime::PEER_LOG_FILE)).unwrap_or_default();
    let received: Vec<_> = log
        .lines()
        .filter_map(|line| line.split_once(" ms: ").map(|(_, event)| event))
        .filter(|event| realtime::BARGE_IN_GATES.contains(event) || *event == realtime::GESTURE_GATE)
        .collect();
    if log.contains(realtime::GATE_TIMEOUT) {
        let events: Vec<_> = probe["events"].as_array().into_iter().flatten().filter_map(|event| event["type"].as_str()).collect();
        let gestures = jsonl(codex, "gesture.jsonl").len();
        panic!("Realtime acknowledgement timed out after {received:?}; browser events {events:?}; gesture tool replies {gestures}");
    }
    if script_ended {
        let [first, cut] = realtime::BARGE_IN_GATES;
        let expected: &[_] = if gesture { &[first, realtime::GESTURE_GATE, cut] } else { &[first, cut] };
        assert_eq!(received, expected, "the fake peer received the required acknowledgements in order");
    }
}

#[test]
fn realtime_subtitles_barge_in_and_a_camera_frame() {
    let test = "realtime_subtitles_barge_in_and_a_camera_frame";
    // Drive the encoder's clock just inside the 3,000 ms throttle window.
    let Some(seen) = voice_call_with(test, Voice::Realtime, true, true, &camera_probe(), "", &[("fake-gated-barge-in", "")]) else {
        return;
    };
    assert_eq!(seen.probe["cameraClockReads"], json!([1000, 3999]), "both attempts reached the encoder's throttle check");
    check_subtitles_and_barge_in(&seen.probe, Voice::Realtime);
    // Another agent's text during the call: the page sends it on the call's
    // channel as the user's, and asks for the reply.
    let sent = seen.text_reply.as_ref().unwrap();
    let text = json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Your build passed"}]});
    assert_eq!(sent[..2], [json!({"type": "conversation.item.create", "item": text}), json!({"type": "response.create"})]);
    check_false_trigger(&seen.probe);
    // The camera was asked for, with the microphone, and the tool saw.
    the_tool_saw(&seen);

    // One frame, when the user started speaking: a JPEG of at most 640 px,
    // in one message within the data channel's default limit.
    let limit = realtime::DEFAULT_MESSAGE_MAX as usize;
    assert!(seen.received.iter().all(|m| m.len() <= limit), "a message over {limit} bytes");
    let frames = images(&seen.messages());
    assert_eq!(frames.len(), 1, "the second trigger was inside the camera throttle window");
    assert!(notes(&seen.messages()).is_empty(), "a note was sent on the Realtime API");
    // The Realtime API sees the frames itself: no GPT-Live rules.
    camera_rule(&seen, false);
    gesture_rule(&seen, false);
    for frame in frames {
        let data = frame.strip_prefix("data:image/jpeg;base64,").expect("a JPEG data URL");
        let jpeg = base64::engine::general_purpose::STANDARD.decode(data).unwrap();
        assert_eq!(&jpeg[..3], [0xFF, 0xD8, 0xFF], "not a JPEG");
        let (w, h) = jpeg_size(&jpeg).expect("a JPEG frame header");
        assert!(w > 0 && h > 0 && w.max(h) <= 640, "{w}x{h}");
    }
}

/// Also a gesture while the droid speaks: it plays, and the voice goes on.
#[test]
fn realtime_subtitles_and_barge_in_without_the_camera_and_a_gesture() {
    let test = "realtime_subtitles_and_barge_in_without_the_camera_and_a_gesture";
    let js = [VOICE_LEVEL, GATED_BARGE_IN].join("\n");
    let files = [("fake-gated-barge-in", ""), ("fake-gesture-in-call", "nod")];
    let Some(seen) = voice_call_with(test, Voice::Realtime, false, false, &js, "", &files) else { return };
    check_subtitles_and_barge_in(&seen.probe, Voice::Realtime);
    no_video(&seen);
    check_gesture_while_speaking(&seen, "nod");
}

const GATED_BARGE_IN: &str = "window.__gatedBargeIn = { gesture: 'nod' };";
