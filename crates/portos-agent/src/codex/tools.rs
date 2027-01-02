//! Declare and answer client tools and forward call notifications.

use super::{BrainEvent, CodexIo, Gestures, RpcError, Surfaces, Tools, Value, json, mpsc};
use crate::avatar::{LOOK_TIMEOUT, no_camera};
use crate::surface;
use base64::Engine as _;
use codex_jsonrpc::Message;
use portos_codex::{CodexEvent, EventKind, client};

/// The `camera` tool's name.
pub const CAMERA_TOOL: &str = "camera";

/// The `camera` tool as `thread/start`'s `dynamicTools` declares it. Codex
/// may run the brain's tools from JavaScript (its code mode), where a tool's
/// answer is one string and a picture is seen only once passed to `image()`:
/// the answer is the picture alone, so that string is its `data:` URL.
pub(super) fn camera_tool() -> Value {
    json!({
        "name": CAMERA_TOOL,
        "description": "Look through this computer's camera during a voice call. Returns the picture it sees now, as an image \
            (from JavaScript, a `data:` URL string: look at it with `image(await tools.camera({}))`). \
            Call it once whenever the person asks what you see or shows you something.",
        "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
    })
}

/// The `gesture` tool's name.
pub const GESTURE_TOOL: &str = "gesture";

/// The `gesture` tool as `thread/start`'s `dynamicTools` declares it: the
/// gestures there are now, each with what it means.
pub(crate) fn gesture_tool(gestures: &Gestures) -> Value {
    let all = gestures.all();
    let list: Vec<String> = all.iter().map(|g| format!("{} ({})", g.name, g.description.trim_end_matches('.'))).collect();
    let names: Vec<&str> = all.iter().map(|g| g.name.as_str()).collect();
    json!({
        "name": GESTURE_TOOL,
        "description": format!(
            "Show a gesture on your character in the droid's window: a short movement, then back to normal. \
            Call it when the person asks you to wave, nod and so on, or when one fits what you say. \
            It returns at once; the gesture plays while you go on. The gestures: {}.",
            list.join("; ")
        ),
        "inputSchema": {
            "type": "object",
            "properties": {"name": {"type": "string", "enum": names, "description": "Which gesture."}},
            "required": ["name"],
            "additionalProperties": false,
        },
    })
}

/// The `gesture` tool's answer: what is showing, or the typed error as text.
fn gesture_answer(shown: Result<crate::gestures::Gesture, RpcError>) -> Value {
    match shown {
        Ok(g) => json!({"contentItems": [
            {"type": "inputText", "text": format!("Showing {} on the droid's character for {} ms.", g.name, g.duration_ms)},
        ], "success": true}),
        Err(e) => {
            let text = serde_json::to_string(&e).unwrap_or_else(|_| e.message.clone());
            json!({"contentItems": [{"type": "inputText", "text": text}], "success": false})
        }
    }
}

/// The `end_call` tool's name.
pub const END_CALL_TOOL: &str = "end_call";

/// The `end_call` tool as `thread/start`'s `dynamicTools` declares it.
pub(super) fn end_call_tool() -> Value {
    json!({
        "name": END_CALL_TOOL,
        "description": "Hang up the voice call. Use it when the person says goodbye or asks you to stop, end the call or hang up; \
            say a short goodbye first. The call ends once your goodbye has played. Only for a voice call, not a text request.",
        "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
    })
}

/// The `end_call` tool's answer: in a call (`in_call`), that it is ending;
/// in a text turn, that there is no call to hang up.
pub(super) fn end_call_answer(in_call: bool) -> Value {
    let (text, success) = if in_call {
        ("The call is ending: it hangs up as soon as your goodbye has played. Say nothing more.", true)
    } else {
        ("There is no voice call to hang up: this is a text request. Just answer it.", false)
    };
    json!({"contentItems": [{"type": "inputText", "text": text}], "success": success})
}

/// The surface tools' names: each takes the `generative-ui` message's body.
pub const SURFACE_TOOLS: [&str; 3] = ["show_surface", "update_surface", "close_surface"];

/// The surface tools as `thread/start`'s `dynamicTools` declares them.
pub(crate) fn surface_tools() -> Vec<Value> {
    let a2ui = json!({
        "type": "array",
        "description": "A2UI 1.0 messages, applied in order. Each is {\"version\": \"1.0\"} plus one of createSurface {surfaceId, catalogId}, \
            updateComponents {surfaceId, components} or updateDataModel {surfaceId, path, value}.",
        "items": {"type": "object"},
    });
    let components = surface::catalog::names().join(", ");
    vec![
        json!({
            "name": SURFACE_TOOLS[0],
            "description": format!("Show a card of UI in your window, beside your face: replaces any surface shown. a2ui starts with \
                createSurface (catalogId {}), then updateComponents with a component whose id is \"root\". Components: {components}. \
                A Button's action {{\"event\": {{\"name\", \"context\"}}}} comes back to you as a turn when it is clicked.", surface::catalog::BASIC_CATALOG),
            "inputSchema": {
                "type": "object",
                "properties": {"surfaceId": {"type": "string"}, "a2ui": a2ui},
                "required": ["surfaceId", "a2ui"],
            },
        }),
        json!({
            "name": SURFACE_TOOLS[1],
            "description": "Change the surface shown: updateComponents (by id) and updateDataModel messages, no createSurface.",
            "inputSchema": {
                "type": "object",
                "properties": {"surfaceId": {"type": "string"}, "a2ui": a2ui},
                "required": ["surfaceId", "a2ui"],
            },
        }),
        json!({
            "name": SURFACE_TOOLS[2],
            "description": "Take the surface away.",
            "inputSchema": {"type": "object", "properties": {"surfaceId": {"type": "string"}}, "required": ["surfaceId"]},
        }),
    ]
}

/// A surface tool's call, answered as text: what changed, or the typed
/// error (as JSON) for the brain to correct its surface.
pub(crate) fn surface_answer(surfaces: &Surfaces, tool: &str, arguments: &Value) -> Value {
    let done = match tool {
        "show_surface" => surfaces.show(arguments).map(|sequence| format!("Shown, sequence {sequence}.")),
        "update_surface" => surfaces.update(arguments).map(|sequence| format!("Updated, sequence {sequence}.")),
        _ => surfaces.close(arguments).map(|()| "Closed.".to_owned()),
    };
    match done {
        Ok(text) => json!({"contentItems": [{"type": "inputText", "text": text}], "success": true}),
        Err(e) => {
            let text = serde_json::to_string(&e).unwrap_or_else(|_| e.message.clone());
            json!({"contentItems": [{"type": "inputText", "text": text}], "success": false})
        }
    }
}

/// The `camera` tool's answer: the picture alone (see [`camera_tool`]), or
/// the typed error as text.
pub(super) fn camera_answer(picture: Result<Vec<u8>, RpcError>) -> Value {
    match picture {
        Ok(jpeg) => {
            let url = format!("data:image/jpeg;base64,{}", base64::engine::general_purpose::STANDARD.encode(jpeg));
            json!({"contentItems": [{"type": "inputImage", "imageUrl": url}], "success": true})
        }
        Err(e) => {
            let text = serde_json::to_string(&e).unwrap_or_else(|_| e.message.clone());
            json!({"contentItems": [{"type": "inputText", "text": text}], "success": false})
        }
    }
}

// Realtime calls can arrive without a turn/started notification. The owner
// has already checked the thread. Keep every (turn, call) pair until it retires.
// Length-prefix the turn so opaque IDs with separators cannot alias.
fn reserve(calls: &mut portos_inference::CallLedger, params: &Value) -> bool {
    let id = |key: &str| {
        params.get(key).and_then(Value::as_str).filter(|id| !id.is_empty() && id.len() <= 256 && !id.chars().any(char::is_control))
    };
    let (Some(turn), Some(call)) = (id("turnId"), id("callId")) else { return false };
    calls.len() < 4096 && calls.reserve(&format!("{}:{turn}{call}", turn.len()))
}

/// A message no call is waiting for: a surface, `camera` or `gesture` tool call is
/// answered, any other request is refused, a notification the droid acts on
/// is passed on. `wait` is false while a text turn holds the IO: a tool
/// that must wait for the page answers at once that it cannot.
pub(super) fn aside(
    forward: &mpsc::UnboundedSender<BrainEvent>,
    tools: &mut Tools,
    wait: bool,
    thread: Option<&str>,
    io: &mut CodexIo,
    message: Message,
) {
    // Stale transcripts, close events and turns must not reach the avatar.
    // Refuse old tool requests too, including a late end_call.
    if let Message::Notification { method, params, .. } | Message::Request { method, params, .. } = &message
        && (method.starts_with("thread/realtime/") || method.starts_with("turn/") || method.starts_with("item/"))
        && thread.is_none_or(|id| params.get("threadId").and_then(Value::as_str) != Some(id))
    {
        client::refuse_requests(io, message);
        return;
    }
    if let Message::Request { id, method, params } = &message
        && method == "item/tool/call"
        && !reserve(&mut tools.calls, params)
    {
        let _ = io.respond(
            id,
            &json!({"success":false, "contentItems":[{"type":"inputText",
            "text":"Tool request refused. An earlier call may have acted. Verify its outcome before repeating."}]}),
        );
        return;
    }
    if answer_tool(forward, tools, wait, io, &message) {
        return;
    }
    if let Message::Notification { method, params, .. } = &message {
        if let Some(usage) = &tools.usage {
            usage.notification(method, params);
        }
        // The call's lifecycle, for the daemon log; never the params, which
        // can name the account.
        if method.starts_with("thread/realtime/") && !method.contains("delta") {
            let role = params.get("role").and_then(Value::as_str).unwrap_or_default();
            eprintln!("codex note: {method} {role}");
        }
        // The brain's own turns during a call: the kind of each step only.
        if method == "item/started" || method == "turn/completed" {
            let kind = params.pointer("/item/type").or_else(|| params.pointer("/turn/status")).and_then(Value::as_str).unwrap_or_default();
            eprintln!("codex note: {method} {kind}");
        }
        if let Some(event) = brain_event(&message) {
            let _ = forward.send(event);
        }
    }
    if let Message::Request { method, .. } = &message {
        eprintln!("codex note: refused {method}");
    }
    client::refuse_requests(io, message);
}

pub(super) fn brain_event(message: &Message) -> Option<BrainEvent> {
    if let Message::Notification { method, .. } = message
        && let Some(on) = match method.as_str() {
            "turn/started" => Some(true),
            "turn/completed" => Some(false),
            _ => None,
        }
    {
        return Some(BrainEvent::Working(on));
    }
    // portos-codex reads only a transcript's `done`; its deltas are read here.
    if let Message::Notification { method, params, .. } = message
        && method == "thread/realtime/transcript/delta"
    {
        let text = |key: &str| params.get(key).and_then(Value::as_str).map(str::to_owned);
        return Some(BrainEvent::TranscriptDelta { role: text("role")?, text: text("delta")? });
    }
    Some(match CodexEvent::from_message(message)?.kind {
        EventKind::TranscriptDone { role, text, .. } => BrainEvent::Transcript { role, text },
        EventKind::CallClosed { thread_id, reason } => BrainEvent::CallClosed { thread: thread_id, reason },
        EventKind::LoginCompleted { success, .. } => BrainEvent::LoginCompleted { success },
    })
}

fn answer_tool(forward: &mpsc::UnboundedSender<BrainEvent>, tools: &Tools, wait: bool, io: &mut CodexIo, message: &Message) -> bool {
    if let Message::Request { id, method, params } = message
        && method == "item/tool/call"
        && let Some(surfaces) = &tools.surfaces
        && let Some(tool) = params.get("tool").and_then(Value::as_str).filter(|t| SURFACE_TOOLS.contains(t))
    {
        // The tool's name only: the surface can carry what the user said.
        eprintln!("codex note: {tool} tool");
        let arguments = params.get("arguments").cloned().unwrap_or(Value::Null);
        let _ = io.respond(id, &surface_answer(surfaces, tool, &arguments));
        return true;
    }
    if let Message::Request { id, method, params } = message
        && method == "item/tool/call"
        && params.get("tool").and_then(Value::as_str) == Some(GESTURE_TOOL)
        && let Some(gestures) = &tools.gestures
    {
        // Telling the page does not wait: answered here, in a turn or a call.
        let name = params.pointer("/arguments/name").and_then(Value::as_str).unwrap_or_default();
        let shown = gestures.show(name);
        match &shown {
            Ok(g) => eprintln!("codex note: gesture tool {}", g.name),
            Err(e) => eprintln!("agent: gesture tool: {}", e.message),
        }
        let _ = io.respond(id, &gesture_answer(shown));
        return true;
    }
    if let Message::Request { id, method, params } = message
        && method == "item/tool/call"
        && params.get("tool").and_then(Value::as_str) == Some(END_CALL_TOOL)
        && tools.hang_up
    {
        // A call's turn: the droid hangs up once its goodbye has played.
        // A text turn has no call to hang up.
        eprintln!("codex note: end_call tool{}", if wait { "" } else { " in a text turn" });
        if wait {
            let _ = forward.send(BrainEvent::HangUp);
        }
        let _ = io.respond(id, &end_call_answer(wait));
        return true;
    }
    if let Message::Request { id, method, params } = message
        && method == "item/tool/call"
        && params.get("tool").and_then(Value::as_str) == Some(CAMERA_TOOL)
        && let Some(camera) = &tools.camera
    {
        if wait {
            eprintln!("codex note: camera tool");
            let (camera, answers, id, generation) = (camera.clone(), tools.answers.clone(), id.clone(), tools.generation);
            tokio::spawn(async move {
                let picture = camera.look(LOOK_TIMEOUT).await;
                if let Err(e) = &picture {
                    eprintln!("agent: camera tool: {}", e.message);
                }
                let _ = answers.send((generation, id, camera_answer(picture)));
            });
        } else {
            let busy = no_camera("the camera answers only the voice call's turns, not a text turn");
            let _ = io.respond(id, &camera_answer(Err(busy)));
        }
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_replay_is_scoped_to_a_turn_within_one_thread() {
        let mut calls = portos_inference::CallLedger::default();
        let first = json!({"turnId":"a:b","callId":"c"});
        assert!(reserve(&mut calls, &first));
        assert!(!reserve(&mut calls, &first));
        assert!(reserve(&mut calls, &json!({"turnId":"a","callId":"b:c"})));
        assert!(reserve(&mut calls, &json!({"turnId":"next","callId":"c"})));
        assert!(!reserve(&mut calls, &json!({"turnId":"next"})));
        assert!(!reserve(&mut calls, &json!({"turnId":"","callId":"c"})));
        assert_eq!(calls.len(), 3);
    }
}
