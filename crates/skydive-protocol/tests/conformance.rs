//! The code that speaks the protocol and the documents in `api/skydive/` agree: the documents'
//! examples, the generated types, the data-channel codec, the HTTP request and the SDP offer.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

#[path = "support/schema.rs"]
mod schema;

use std::collections::BTreeSet;

use portos_skydive_core::bounded::BumpArena;
use portos_skydive_core::ids::{IdStr, Revision};
use portos_skydive_core::time::{MonoTime, NtpMs};
use portos_skydive_core::wire::types::{self as wire, Command, HeldKey, HeldKeys, In, Out};
use portos_skydive_core::wire::{decode_text, encode, history};
use portos_skydive_transport::str0m_transport::{Str0mConfig, Str0mTransport};
use portos_skydive_transport::transport::Transport as _;
use portos_skydive_transport::{Profile, events};
use schema::check_named;
use serde_json::{Value, json};
use skydive_protocol::{
    ClientEvent, ClientEventType, CommandType, CreateSessionRequest, CreateSessionResponse, ServerEvent, ServerEventType, webrtc,
};

const ARENA: usize = 65_536;

fn document(name: &str) -> Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../api/skydive").join(name);
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// Every example of the messages of `union`.
fn examples(doc: &Value, union: &str) -> Vec<Value> {
    let members: Vec<&str> =
        doc["components"]["schemas"][union]["oneOf"].as_array().unwrap().iter().map(|m| m["$ref"].as_str().unwrap()).collect();
    let messages = doc["channels"]["events"]["messages"].as_object().unwrap().values();
    let of_union = messages.filter(|m| members.contains(&m["payload"]["$ref"].as_str().unwrap()));
    of_union.flat_map(|m| m["examples"].as_array().unwrap()).map(|e| e["payload"].clone()).collect()
}

fn types<'a>(events: impl IntoIterator<Item = &'a Value>) -> BTreeSet<&'a str> {
    events.into_iter().map(|e| e["type"].as_str().unwrap()).collect()
}

fn commands(events: &[Value]) -> Vec<&Value> {
    events.iter().filter_map(|e| e["updates"].as_array()).flatten().filter_map(|u| u.get("command")).collect()
}

/// `value` with every number as a float: JSON does not tell 300 from 300.0.
fn floats(value: Value) -> Value {
    match value {
        Value::Number(n) => json!(n.as_f64()),
        Value::Array(list) => list.into_iter().map(floats).collect(),
        Value::Object(o) => Value::Object(o.into_iter().map(|(k, v)| (k, floats(v))).collect()),
        other => other,
    }
}

/// Whether the client takes `event` whole: no refusal, and no command it cannot read.
fn accepted(event: &Value) -> bool {
    let mut arena = BumpArena::<ARENA>::new();
    match decode_text(&event.to_string(), &mut arena) {
        Err(_) => false,
        Ok(In::Commands(batch)) => {
            batch.updates.iter(&arena).all(|u| !matches!(u.command, Some(Command::Invalid { .. } | Command::Unknown { .. })))
        }
        Ok(_) => true,
    }
}

#[test]
fn every_example_fits_its_schema_and_the_generated_types() {
    let doc = document("asyncapi.json");
    let (server, client) = (examples(&doc, "ServerEvent"), examples(&doc, "ClientEvent"));
    assert_eq!(types(&server), ServerEventType::NAMES.into(), "an example of every server event");
    assert_eq!(types(&client), ClientEventType::NAMES.into(), "an example of every client event");
    assert_eq!(types(commands(&server)), CommandType::NAMES.into(), "an example of every command");
    for e in &server {
        check_named(&doc, "ServerEvent", e).unwrap_or_else(|why| panic!("{e}: {why}"));
        let typed: ServerEvent<'_> = serde_json::from_str(&e.to_string()).unwrap();
        assert_eq!(floats(serde_json::to_value(typed).unwrap()), floats(e.clone()));
        assert!(accepted(e), "the client refuses {e}");
    }
    for e in &client {
        check_named(&doc, "ClientEvent", e).unwrap_or_else(|why| panic!("{e}: {why}"));
        let typed: ClientEvent<'_> = serde_json::from_str(&e.to_string()).unwrap();
        assert_eq!(floats(serde_json::to_value(typed).unwrap()), floats(e.clone()));
    }
}

/// The paths of the required fields of `value`, by its schema.
fn required(doc: &Value, schema: &Value, value: &Value, at: &str, out: &mut Vec<String>) {
    if let Some(r) = schema["$ref"].as_str() {
        return required(doc, doc.pointer(&r[1..]).unwrap(), value, at, out);
    }
    if let Some(members) = schema["oneOf"].as_array().filter(|_| schema["properties"].is_null()) {
        let member = members.iter().find(|m| schema::check(doc, m, value).is_ok()).unwrap();
        return required(doc, member, value, at, out);
    }
    out.extend(schema["required"].as_array().into_iter().flatten().map(|k| format!("{at}/{}", k.as_str().unwrap())));
    for (name, s) in schema["properties"].as_object().into_iter().flatten() {
        if let Some(v) = value.get(name) {
            required(doc, s, v, &format!("{at}/{name}"), out);
        }
    }
    for (i, v) in value.as_array().into_iter().flatten().enumerate() {
        required(doc, &schema["items"], v, &format!("{at}/{i}"), out);
    }
}

/// The client's hand-written reader needs what the schemas say is required, and nothing more.
#[test]
fn the_client_requires_what_the_schemas_require() {
    /// Fields the codec takes without: a later step checks them, or the client only passes them on.
    const LATER: [&str; 11] = [
        "/session/state_revision", // the session's state machine compares these with the request
        "/session/window_index",
        "/session/history",
        "/session/history/id",
        "/session/history/number",
        "/session/history/resume",
        "/session/history/retention_days",
        "/session/history/remaining_items",
        "/update/items/0/id", // items and tasks are stored as they came
        "/update/items/0/kind",
        "/update/tasks/0/id",
    ];
    let doc = document("asyncapi.json");
    let (mut lenient, mut strict) = (BTreeSet::new(), Vec::new());
    for event in examples(&doc, "ServerEvent") {
        let mut paths = Vec::new();
        required(&doc, &doc["components"]["schemas"]["ServerEvent"], &event, "", &mut paths);
        for path in &paths {
            let (parent, field) = path.rsplit_once('/').unwrap();
            let mut without = event.clone();
            without.pointer_mut(parent).unwrap().as_object_mut().unwrap().remove(field);
            assert!(check_named(&doc, "ServerEvent", &without).is_err(), "{path} of {event}");
            if accepted(&without) {
                lenient.insert(path.clone());
            }
        }
        for field in event.as_object().unwrap().keys().filter(|k| !paths.contains(&format!("/{k}"))) {
            let mut without = event.clone();
            without.as_object_mut().unwrap().remove(field);
            if check_named(&doc, "ServerEvent", &without).is_ok() && !accepted(&without) {
                strict.push(format!("{field} of {}", event["type"]));
            }
        }
    }
    assert_eq!(strict, [""; 0], "the client needs a field the schema calls optional");
    let unexpected: Vec<_> = lenient.iter().filter(|p| !LATER.contains(&p.as_str())).collect();
    assert!(unexpected.is_empty(), "the client takes an event without {unexpected:?}");
}

/// Everything the client can send fits the schemas, in the generated types' own order.
#[test]
fn every_event_the_client_writes_fits_the_schemas() {
    let doc = document("asyncapi.json");
    let mut arena = BumpArena::<ARENA>::new();
    let text = arena.alloc("say \"hi\"\n\u{1}é".as_bytes()).unwrap();
    let id = IdStr::new("id_1").unwrap();
    let ntp = NtpMs(4_007_488_800_000);
    let mut held = HeldKeys::new();
    for key in ["cmd", "a", "~"] {
        held.push(HeldKey::from_name(key).unwrap()).unwrap();
    }
    let result = wire::CommandResult {
        held,
        command_id: id,
        status: wire::ResultStatus::Succeeded,
        code: None,
        timestamp: Some(MonoTime::from_ms(12_345)),
        output: None,
    };
    let mut all = vec![
        Out::Telemetry(wire::TelemetryRecord::Startup {
            observed_at: ntp,
            offer_to_data_channel_open_ms: 1,
            data_channel_open_to_session_created_ms: 2,
        }),
        Out::Telemetry(wire::TelemetryRecord::Command {
            observed_at: ntp,
            command_id: id,
            capture: ntp,
            capture_to_ready_ms: 1,
            ready_to_start_ms: 2,
            execution_ms: 3,
        }),
        Out::Telemetry(wire::TelemetryRecord::Guardian { observed_at: ntp, check_id: id, client_wait_ms: 1 }),
        Out::CommandResult(result),
        Out::SessionClose,
        Out::AttachmentUnavailable(wire::AttachmentRef { transfer_id: id, attachment_id: id }),
    ];
    all.extend(wire::UpdateOutcome::ALL.map(|outcome| {
        Out::MemoryUpdated(wire::MemoryUpdated { update_id: id, outcome, revision: Some(Revision(8)), reason: Some(text) })
    }));
    all.extend(wire::ReviewOutcome::ALL.map(|review| Out::ReviewResult { result, review }));
    all.extend(wire::ResultCode::ALL.map(|code| {
        Out::CommandResult(wire::CommandResult { status: wire::ResultStatus::Failed, code: Some(code), timestamp: None, ..result })
    }));
    all.extend(
        wire::NackScope::ALL.map(|scope| {
            Out::InputNack(wire::InputNack { scope, since: MonoTime::from_ms(3_150), latest: MonoTime::from_ms(3_183), held })
        }),
    );
    all.extend(wire::TextSource::ALL.map(|source| Out::InputText { text, source }));
    all.extend(wire::ToolStatus::ALL.map(|status| Out::ToolResult { call_id: id, status, output: text }));
    all.extend(
        wire::ClientErrorCode::ALL
            .map(|code| Out::ClientError(wire::ClientError { code, message: text, command_id: Some(id), observed_at: ntp })),
    );
    let mut written: Vec<String> = all.iter().map(|out| encode(out, "3F2504E0-4F89-41D3-9A0C-0305E82C3301", &arena)).collect();
    // What the transport writes itself, and a legacy history page.
    written.push(events::startup_telemetry(1, 2, ntp.0));
    written.push(events::session_close());
    let mut ids = portos_skydive_core::ids::EventIds::new(1);
    for packet in history::encode_history(Revision(7), 0, true, &[b"[]".to_vec()], &mut ids).unwrap() {
        written.push(String::from_utf8(packet.bytes().to_vec()).unwrap());
    }
    let values: Vec<Value> = written.iter().map(|w| serde_json::from_str(w).unwrap()).collect();
    for (text, value) in written.iter().zip(&values) {
        check_named(&doc, "ClientEvent", value).unwrap_or_else(|why| panic!("{text}: {why}"));
        let typed: ClientEvent<'_> = serde_json::from_str(text).unwrap();
        assert_eq!(serde_json::to_string(&typed).unwrap(), *text);
    }
    assert_eq!(types(&values), ClientEventType::NAMES.into(), "every client event is written");
    let nack = values.iter().find(|v| v["type"] == "computer.input.nack").unwrap();
    assert_eq!(nack["nack"], "NACK user-input scope=pointer since=3.150000 latest=3.183000", "the form of the schema's pattern");
}

#[test]
fn a_history_frame_has_the_documented_header() {
    let doc = document("asyncapi.json");
    let layout = doc["components"]["schemas"]["HistoryFrame"]["x-binary-layout"].as_array().unwrap().clone();
    let frame = history::encode_frames(Revision(7), 2, b"[]").unwrap().remove(0);
    let ends = layout.iter().skip(1).map(|f| f["offset"].as_u64().unwrap());
    let read: Vec<u64> = layout
        .iter()
        .zip(ends)
        .map(|(f, end)| {
            let at = usize::try_from(f["offset"].as_u64().unwrap()).unwrap();
            frame[at..usize::try_from(end).unwrap()].iter().fold(0, |n, b| n << 8 | u64::from(*b))
        })
        .collect();
    assert_eq!(read, [7, 2, 0, 1], "revision, page, chunk and count");
    assert_eq!(history::inflate_page(&frame[webrtc::HISTORY_FRAME_HEADER_LEN..], 16).unwrap(), b"[]");
}

#[test]
fn the_session_request_fits_the_schema() {
    let doc = document("openapi.json");
    let call = &doc["paths"]["/realtime/sd"]["post"];
    for (name, example) in call["requestBody"]["content"]["application/json"]["examples"].as_object().unwrap() {
        let body = &example["value"];
        check_named(&doc, "CreateSessionRequest", body).unwrap_or_else(|why| panic!("{name}: {why}"));
        let typed: CreateSessionRequest<'_> = serde_json::from_value(body.clone()).unwrap();
        assert_eq!(serde_json::to_value(typed).unwrap(), *body);
    }
    let answer = &call["responses"]["201"]["content"]["application/json"]["example"];
    check_named(&doc, "CreateSessionResponse", answer).unwrap();
    serde_json::from_value::<CreateSessionResponse<'_>>(answer.clone()).unwrap();

    let mut profile = Profile::macos_recorded().unwrap();
    for effort in skydive_protocol::ReasoningEffort::ALL {
        profile.set_reasoning_effort(effort);
        let mut again = profile.fresh_init(2);
        again.instant_connect = true;
        for init in [profile.first_run_init(1), again] {
            let body: Value = serde_json::from_slice(&profile.request_body(&init, "v=0\r\n").unwrap()).unwrap();
            // Not the body itself: a test never prints one.
            check_named(&doc, "CreateSessionRequest", &body).unwrap();
            assert_eq!(body["session"]["computer"]["reasoning_effort"], effort.as_str());
        }
    }
    let url = format!("{}/realtime/sd", doc["servers"][0]["url"].as_str().unwrap());
    assert_eq!(profile.endpoint, url);
    let documented: Vec<_> =
        call["parameters"].as_array().unwrap().iter().map(|p| (p["name"].as_str().unwrap(), p["example"].as_str().unwrap())).collect();
    let sent: Vec<_> = profile.headers.iter().map(|(k, v)| (k.as_str(), v.as_str())).filter(|(k, _)| *k != "accept").collect();
    assert_eq!(sent, documented, "OpenAPI names `accept` in words only: it ignores a parameter with that name");
}

/// The recorded identity and the offer the client really makes have the documented shape.
#[test]
fn the_offer_matches_the_webrtc_profile() {
    let p = Profile::macos_recorded().unwrap();
    assert_eq!((p.data_channel_id, p.data_channel_label.as_str()), (webrtc::DATA_CHANNEL_ID, webrtc::DATA_CHANNEL_LABEL));
    assert_eq!((p.video.payload_type, p.video.rtx_payload_type), (webrtc::VIDEO_PAYLOAD_TYPE, webrtc::VIDEO_RTX_PAYLOAD_TYPE));
    assert_eq!(p.video.profile_level_id, webrtc::VIDEO_PROFILE_LEVEL_ID);
    assert_eq!(p.video.sps_profile_level_id, webrtc::VIDEO_SPS_PROFILE_LEVEL_ID);
    assert_eq!(
        (p.audio.payload_type, p.audio.clock_rate, p.audio.channels),
        (webrtc::AUDIO_PAYLOAD_TYPE, webrtc::AUDIO_CLOCK_RATE, webrtc::AUDIO_CHANNELS)
    );
    assert_eq!((p.audio.min_ptime, p.audio.inband_fec), (webrtc::AUDIO_MIN_PTIME_MS, webrtc::AUDIO_INBAND_FEC));
    assert_eq!(p.request_timeout.as_millis(), u128::from(webrtc::REQUEST_TIMEOUT_MS));

    let mut config = Str0mConfig::from_profile(&p);
    config.host = Some(std::net::Ipv4Addr::LOCALHOST.into());
    let sdp = Str0mTransport::new(config).unwrap().offer().unwrap();
    let mut media: Vec<Vec<&str>> = Vec::new();
    for line in sdp.lines() {
        if line.starts_with("m=") {
            media.push(Vec::new());
        }
        if let Some(m) = media.last_mut() {
            m.push(line);
        }
    }
    let kinds: Vec<_> = media.iter().map(|m| m[0][2..].split(' ').next().unwrap()).collect();
    assert_eq!(kinds, webrtc::PEER_MEDIA_LINES);
    let (audio, video, data) = (&media[0], &media[1], &media[2]);
    // The line's own text is not printed: an offer carries the ICE password.
    let has = |m: &[&str], line: &str| assert!(m.contains(&line), "the offer has no {line:?}");
    for (m, direction) in [(audio, webrtc::AUDIO_DIRECTION), (video, webrtc::VIDEO_DIRECTION)] {
        assert!(m[0].contains(webrtc::PEER_PROTOCOL));
        has(m, &format!("a={direction}"));
        has(m, "a=rtcp-mux");
        has(m, &format!("a=setup:{}", webrtc::DTLS_OFFER_SETUP));
    }
    let feedback = |m: &[&str], pt: u8| -> BTreeSet<String> {
        m.iter().filter_map(|l| l.strip_prefix(&format!("a=rtcp-fb:{pt} "))).map(str::to_owned).collect()
    };
    has(
        audio,
        &format!("a=rtpmap:{} {}/{}/{}", webrtc::AUDIO_PAYLOAD_TYPE, webrtc::AUDIO_CODEC, webrtc::AUDIO_CLOCK_RATE, webrtc::AUDIO_CHANNELS),
    );
    has(audio, &format!("a=fmtp:{} minptime={};useinbandfec=1", webrtc::AUDIO_PAYLOAD_TYPE, webrtc::AUDIO_MIN_PTIME_MS));
    assert_eq!(feedback(audio, webrtc::AUDIO_PAYLOAD_TYPE), webrtc::AUDIO_RTCP_FEEDBACK.map(str::to_owned).into());
    has(video, &format!("a=rtpmap:{} {}/{}", webrtc::VIDEO_PAYLOAD_TYPE, webrtc::VIDEO_CODEC, webrtc::VIDEO_CLOCK_RATE));
    has(video, &format!("a=rtpmap:{} rtx/{}", webrtc::VIDEO_RTX_PAYLOAD_TYPE, webrtc::VIDEO_CLOCK_RATE));
    has(video, &format!("a=fmtp:{} apt={}", webrtc::VIDEO_RTX_PAYLOAD_TYPE, webrtc::VIDEO_PAYLOAD_TYPE));
    let fmtp = format!(
        "a=fmtp:{} level-asymmetry-allowed=1;packetization-mode={};profile-level-id={}",
        webrtc::VIDEO_PAYLOAD_TYPE,
        webrtc::VIDEO_PACKETIZATION_MODE,
        webrtc::VIDEO_PROFILE_LEVEL_ID
    );
    has(video, &fmtp);
    assert_eq!(feedback(video, webrtc::VIDEO_PAYLOAD_TYPE), webrtc::VIDEO_RTCP_FEEDBACK.map(str::to_owned).into());
    has(data, &format!("a=sctp-port:{}", webrtc::SCTP_PORT));
    has(data, &format!("a=max-message-size:{}", webrtc::SCTP_MAX_MESSAGE_SIZE));
    assert_eq!(data.iter().any(|l| l.starts_with("a=sctp-init:")), webrtc::SCTP_INIT_IN_SDP);

    // The header extensions are the documented standard ones, and there is no other SSRC attribute.
    let offered = |m: &[&str]| -> BTreeSet<String> { m.iter().filter_map(|l| l.strip_prefix("a=extmap:")).map(str::to_owned).collect() };
    let documented = |on: fn(&skydive_protocol::RtpHeaderExtension) -> bool| -> BTreeSet<String> {
        webrtc::RTP_HEADER_EXTENSIONS.iter().filter(|e| on(e)).map(|e| format!("{} {}", e.id, e.uri)).collect()
    };
    assert_eq!(offered(audio), documented(|e| e.audio));
    assert_eq!(offered(video), documented(|e| e.video));
    for line in sdp.lines().filter(|l| l.starts_with("a=ssrc")) {
        let attribute = line.split_once(' ').map_or("", |(_, rest)| rest.split(':').next().unwrap());
        assert!(
            ["cname", "msid"].contains(&attribute) || line.starts_with("a=ssrc-group:FID "),
            "an SSRC attribute that is not documented"
        );
    }
}

/// `asyncapi.json` repeats the channel's settings for tools that read only that file.
#[test]
fn the_channel_binding_matches_the_webrtc_profile() {
    let doc = document("asyncapi.json");
    let want = json!({"id": webrtc::DATA_CHANNEL_ID, "label": webrtc::DATA_CHANNEL_LABEL, "protocol": webrtc::DATA_CHANNEL_PROTOCOL,
        "negotiated": webrtc::DATA_CHANNEL_NEGOTIATED, "ordered": webrtc::DATA_CHANNEL_ORDERED, "reliable": webrtc::DATA_CHANNEL_RELIABLE,
        "maxEventBytes": webrtc::DATA_CHANNEL_EVENT_MAX_BYTES, "maxMessageSize": webrtc::SCTP_MAX_MESSAGE_SIZE});
    assert_eq!(doc["channels"]["events"]["x-webrtc-data-channel"], want);
}
