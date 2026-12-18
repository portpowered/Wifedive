//! Build voice instructions and wait for the matching call answer.

use super::{
    CALL_TIMEOUT, CodexIo, Duration, RpcError, STOCK_REFUSAL, Value, Voice, error_codes, json, realtime_needs_patched_codex, rpc_error,
    typed,
};
use codex_jsonrpc::Message;
use portos_codex::RealtimeStart;

/// What GPT-Live is told on a direct call ([`super::CodexBrain::set_direct`]):
/// it only listens and repeats. The brain hears the user without it and
/// has every tool itself.
pub const LIVE_DIRECT_RULE: &str = "You are only the ears and the mouth of an assistant on this computer. The backend hears everything the user says directly, at the same time as you, and does all the work and all the answering itself. So never delegate anything to the backend and never answer, greet, comment or fill silence yourself: when the user speaks, say nothing. When the backend gives you text to say, say exactly that text, word for word, and nothing else.";

/// `thread/realtime/start`'s params for a direct call: GPT-Live gets
/// [`LIVE_DIRECT_RULE`] instead of the hand-off rules, and Codex leaves the
/// brain's answers to the droid (`clientManagedHandoffs`), which says them
/// itself ([`super::Owner::hear`]).
pub(super) fn direct_call_params(start: &RealtimeStart<'_>, speaker: Option<&str>) -> Value {
    let mut params = serde_json::to_value(start).unwrap_or_default();
    if let Some(speaker) = speaker {
        params["voice"] = json!(speaker);
    }
    params["initialItems"] = json!([{"role": "developer", "text": LIVE_DIRECT_RULE}]);
    params["clientManagedHandoffs"] = json!(true);
    // GPT-Live says nothing of its own when it hands work over ("let me
    // check"): on a direct call the brain already has the line.
    params["delegationAckFiller"] = json!(false);
    params
}

/// What GPT-Live is told when the droid has the camera. GPT-Live cannot
/// take images and, untold, answers what it "sees" itself; Codex's own
/// prompt for it calls the brain "the backend".
pub const LIVE_CAMERA_RULE: &str = "This computer's camera is on, but you have no vision: you cannot see the camera or anything \
else. The backend can: it has a camera tool that shows it what the camera sees now. So every question about what is visible \
(what you see, what colour or what thing is in front of the user, what they hold or show) is a task for the backend, like any \
other: delegate it to the backend in that same response, every time, even when you answered a similar question before. Saying \
that you are looking does not look; only delegating does. Never name a colour, a thing or any detail the backend has not told \
you.";

/// What GPT-Live is told when the brain has the `gesture` tool. GPT-Live
/// cannot move the character and, untold, waves in words.
pub const LIVE_GESTURE_RULE: &str = "You have a character on this computer's screen. You cannot move it yourself, but the backend \
can: it has a gesture tool that plays wave, nod, shake_head, thumbs_up, happy, sad, surprised or thinking on it. Whenever the \
user asks you to wave, nod, shake your head, give a thumbs up or make any other gesture or face, delegate the request to the \
backend at once; saying hello is not waving. Then say a few words, and never say you cannot move.";

/// What GPT-Live is told when the brain has the `end_call` tool. GPT-Live
/// cannot hang up and, untold, says goodbye and stays on the line.
pub const LIVE_HANG_UP_RULE: &str = "You cannot end this call yourself, but the backend can: it has an end_call tool that hangs \
up. Whenever the user says goodbye or that they are done, or asks you to stop, end the call or hang up, delegate \"hang up the \
call\" to the backend at once, in that same response, and say only a short goodbye. Saying goodbye does not hang up; only \
delegating does. The call ends once your goodbye has played; never say that you cannot hang up.";

/// `thread/realtime/start`'s params. On GPT-Live, `speaker` names the
/// voice (`RealtimeStart` has no setter for it on `v3` yet; portos-rs
/// should get one), and the call starts with GPT-Live's rules as
/// developer items: [`LIVE_GESTURE_RULE`] with the `gesture` tool,
/// [`LIVE_CAMERA_RULE`] with the camera, [`LIVE_HANG_UP_RULE`] with the
/// `end_call` tool. `tools` says which the brain has: (camera, gesture,
/// `end_call`). Told as the call starts, they are
/// instructions; appended once it is up, GPT-Live may answer them aloud.
/// With the camera, the brain's messages also reach GPT-Live as quiet
/// commentary, so it does not voice a progress note as if it were the
/// answer; the brain's final answer still comes back as the hand-off's
/// result.
pub(super) fn call_params(start: &RealtimeStart<'_>, voice: Voice, speaker: Option<&str>, tools: (bool, bool, bool)) -> Value {
    let (camera, gestures, hang_up) = tools;
    let mut params = serde_json::to_value(start).unwrap_or_default();
    if voice != Voice::Live {
        return params;
    }
    if let Some(speaker) = speaker {
        params["voice"] = json!(speaker);
    }
    let rules: Vec<Value> = [(gestures, LIVE_GESTURE_RULE), (camera, LIVE_CAMERA_RULE), (hang_up, LIVE_HANG_UP_RULE)]
        .into_iter()
        .filter(|(on, _)| *on)
        .map(|(_, text)| json!({"role": "developer", "text": text}))
        .collect();
    if !rules.is_empty() {
        params["initialItems"] = Value::Array(rules);
    }
    if camera {
        params["codexResponseHandoffMode"] = json!("commentary");
    }
    params
}

/// Puts the `live_instructions` setting first in a GPT-Live call's
/// `initialItems`, as a developer item before the droid's rules
/// ([`call_params`]), which it cannot take away. Other voices take none.
pub(super) fn with_live_instructions(params: &mut Value, voice: Voice, text: Option<&str>) {
    let Some(text) = text.filter(|t| voice == Voice::Live && !t.trim().is_empty()) else { return };
    let mut items = match params.get_mut("initialItems").map(Value::take) {
        Some(Value::Array(items)) => items,
        _ => Vec::new(),
    };
    items.insert(0, json!({"role": "developer", "text": text}));
    params["initialItems"] = Value::Array(items);
}

/// Another agent's text (`start-session`'s `initialText`) and the brain's
/// answer to it, for the voice to speak: as a GPT-Live call's opening
/// ([`with_opening`]) or into the call that is up
/// ([`super::CodexBrain::answer_in_call`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opening {
    pub text: String,
    pub answer: String,
}

/// What GPT-Live is told, after the text, of the brain's answer to it: it
/// speaks the answer as its reply. Measured on the Echo (portos-echo #591):
/// a typed request opened as the user's item alone gets no voice turn when
/// it needs a tool, and text appended later is not spoken; a finished
/// answer in the history at call creation is.
pub const OPENING_ANSWERED: &str = "The agent has already done the user's typed request above. Speak its answer to the user now \
as your reply, briefly; do not delegate the request again. The agent's answer: ";

/// The answer's share of a GPT-Live item (Codex refuses an item past 8192
/// tokens, about four bytes each).
const ANSWER_MAX_BYTES: usize = 16_384;

/// `text` cut to at most [`ANSWER_MAX_BYTES`], on a character boundary.
pub(super) fn bounded(text: &str) -> &str {
    if text.len() <= ANSWER_MAX_BYTES {
        return text;
    }
    let mut end = ANSWER_MAX_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Ends a GPT-Live call's `initialItems` with the [`Opening`]: the text as
/// the user's item, then [`OPENING_ANSWERED`] and the answer as a developer
/// item, after the persona and the droid's rules. Other voices take none.
pub(super) fn with_opening(params: &mut Value, voice: Voice, opening: Option<&Opening>) {
    let Some(opening) = opening.filter(|_| voice == Voice::Live) else { return };
    let mut items = match params.get_mut("initialItems").map(Value::take) {
        Some(Value::Array(items)) => items,
        _ => Vec::new(),
    };
    items.push(json!({"role": "user", "text": opening.text}));
    items.push(json!({"role": "developer", "text": format!("{OPENING_ANSWERED}{}", bounded(&opening.answer))}));
    params["initialItems"] = Value::Array(items);
}

/// `thread/realtime/start` with [`call_params`], which `RealtimeStart`
/// cannot carry: the SDP answer, or a typed `CALL_*` error. Messages that
/// are not the call's go to `aside`.
pub(super) async fn start_call(
    io: &mut CodexIo,
    params: &Value,
    thread: &str,
    within: Duration,
    mut aside: impl FnMut(&mut CodexIo, Message),
) -> Result<String, RpcError> {
    const METHOD: &str = "thread/realtime/start";
    // The stock Codex refuses a Realtime API call only once it has started
    // it, with a message about AVAS: the error says what to do instead.
    let failed = |why: &str| {
        if why.contains(STOCK_REFUSAL) {
            realtime_needs_patched_codex(why)
        } else {
            typed(error_codes::UNAVAILABLE, "CALL_FAILED", if why.is_empty() { "the call was refused" } else { why })
        }
    };
    let id = io.begin_request(METHOD, params).map_err(|e| rpc_error(METHOD, e))?;
    let driven = tokio::time::timeout(within, async {
        io.wait_reply_detailed(&id).await.map_err(|e| match e.remote {
            Some(remote) => failed(&remote.message),
            None => rpc_error(METHOD, e.error),
        })?;
        let mut started = false;
        loop {
            let message = io.next_event().await.map_err(|e| rpc_error(METHOD, e))?;
            if let Message::Notification { method, params, .. } = &message
                && params.get("threadId").and_then(Value::as_str) == Some(thread)
            {
                let text = |key: &str| params.get(key).and_then(Value::as_str).unwrap_or_default();
                match method.as_str() {
                    "thread/realtime/started" if !started => {
                        started = true;
                        continue;
                    }
                    "thread/realtime/sdp" if params.get("sdp").and_then(Value::as_str).is_some() => return Ok(text("sdp").to_owned()),
                    "thread/realtime/error" => return Err(failed(text("message"))),
                    "thread/realtime/closed" if started => return Err(failed(text("reason"))),
                    _ => {}
                }
            }
            aside(io, message);
        }
    })
    .await;
    driven.unwrap_or_else(|_| {
        io.cancel(&id);
        Err(typed(error_codes::TIMEOUT, CALL_TIMEOUT, "Codex did not answer the call in time"))
    })
}
