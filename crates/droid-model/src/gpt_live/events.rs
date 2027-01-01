//! The messages on a call's data channel, as far as this side needs them.

use std::time::Duration;

use serde_json::{Value, json};

use crate::Tokens;

/// The function the model hangs up with.
const END_CALL: &str = "end_call";
/// A call, or a response, that is said to have used more than this is misread, and doesn't count.
const LONGEST_CALL: Duration = Duration::from_secs(24 * 60 * 60);
const MOST_TOKENS: u64 = 100_000_000;
/// The most characters kept of a note.
const NOTE: usize = 500;
/// The most bytes in one instruction. The service takes 500 tokens; in the texts said here a token is
/// at least two bytes.
const INSTRUCTION: usize = 1000;

/// What the service tells.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum ServerEvent {
    Started,
    /// The call is over, with the service's own word for why.
    Closed {
        reason: String,
        used: Option<Duration>,
    },
    /// How long the session has been billed for so far.
    Used(Duration),
    /// Some words of whoever the model listens to.
    Heard,
    /// Some words of the model's.
    Said(String),
    /// The model behind the voice started, or finished, some work.
    Working(bool),
    /// The model behind the voice finished a response, which took these tokens.
    Thought {
        response: String,
        tokens: Tokens,
    },
    EndCall {
        note: String,
    },
    /// A call of a function that nobody here has.
    Unknown {
        call_id: String,
    },
    /// A complaint, by its code.
    Error(String),
    Other,
}

impl ServerEvent {
    pub(super) fn read(text: &str) -> ServerEvent {
        let Ok(event) = serde_json::from_str::<Value>(text) else { return ServerEvent::Other };
        let text = |field: &str| event[field].as_str().unwrap_or_default().to_owned();
        match event["type"].as_str().unwrap_or_default() {
            "session.started" => ServerEvent::Started,
            "session.closed" => ServerEvent::Closed { reason: text("reason"), used: seconds(&event) },
            "session.usage.updated" => seconds(&event).map_or(ServerEvent::Other, ServerEvent::Used),
            "session.input_transcript.delta" if !text("delta").trim().is_empty() => ServerEvent::Heard,
            "session.output_transcript.delta" if !text("delta").trim().is_empty() => ServerEvent::Said(text("delta")),
            "session.delegation.created" => ServerEvent::Working(true),
            "response.event" => Self::read_nested(&event["event"]),
            "error" => ServerEvent::Error(safe(event["error"]["code"].as_str().unwrap_or_default())),
            _ => ServerEvent::Other,
        }
    }

    /// What the model behind the voice does.
    fn read_nested(event: &Value) -> ServerEvent {
        match event["type"].as_str().unwrap_or_default() {
            "response.created" => ServerEvent::Working(true),
            "response.completed" | "response.failed" | "response.incomplete" | "response.cancelled" => {
                tokens(&event["response"]).unwrap_or(ServerEvent::Working(false))
            }
            "response.output_item.done" if event["item"]["type"] == "function_call" => {
                let item = &event["item"];
                if item["name"] == END_CALL {
                    return ServerEvent::EndCall { note: note(item["arguments"].as_str().unwrap_or_default()) };
                }
                ServerEvent::Unknown { call_id: item["call_id"].as_str().unwrap_or_default().to_owned() }
            }
            _ => ServerEvent::Other,
        }
    }
}

/// The session's running total, which is billed by the second.
fn seconds(event: &Value) -> Option<Duration> {
    Duration::try_from_secs_f64(event["usage"]["seconds"].as_f64()?).ok().filter(|total| *total <= LONGEST_CALL)
}

/// What a finished response took, when it says so.
fn tokens(response: &Value) -> Option<ServerEvent> {
    let usage = &response["usage"];
    let count = |value: &Value| value.as_u64().filter(|tokens| *tokens <= MOST_TOKENS);
    let (all, output) = (count(&usage["input_tokens"])?, count(&usage["output_tokens"])?);
    // The service counts both kinds in `input_tokens` too, and has a price for each.
    let part = |name: &str, most: u64| usage["input_tokens_details"][name].as_u64().unwrap_or(0).min(most);
    let cached_input = part("cached_tokens", all);
    let cache_write = part("cache_write_tokens", all - cached_input);
    let tokens = Tokens { input: all - cached_input - cache_write, cached_input, cache_write, output };
    Some(ServerEvent::Thought { response: response["id"].as_str()?.to_owned(), tokens })
}

/// The note in a function call's arguments; empty when there is none to read.
fn note(arguments: &str) -> String {
    let arguments: Value = serde_json::from_str(arguments).unwrap_or_default();
    arguments["note"].as_str().unwrap_or_default().trim().chars().take(NOTE).collect()
}

/// A code the service chose, if it looks like one: it goes into the log.
fn safe(code: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-');
    if code.is_empty() || code.len() > 64 || !code.chars().all(plain) { "unknown".into() } else { code.into() }
}

/// Makes the messages for the service, each with an id of its own.
#[derive(Default)]
pub(super) struct ClientEvents {
    sent: u64,
}

impl ClientEvents {
    fn event(&mut self, mut body: Value) -> String {
        self.sent += 1;
        body["event_id"] = json!(format!("runner_{}", self.sent));
        body.to_string()
    }

    /// Tells the model `text`, in as many messages as it takes.
    pub(super) fn instructions(&mut self, text: &str) -> Vec<String> {
        // No delegation: it is for the whole session.
        pieces(text)
            .into_iter()
            .map(|content| self.event(json!({"type": "session.instructions.append", "content": content, "delegation_id": null})))
            .collect()
    }

    /// Answers a call of a function that doesn't exist, and lets the model go on.
    pub(super) fn no_such_function(&mut self, call_id: &str) -> [String; 2] {
        let output = json!({"error": "There is no such function."}).to_string();
        let item = json!({"type": "function_call_output", "call_id": call_id, "output": output});
        [self.event(json!({"type": "response.item.create", "item": item})), self.event(json!({"type": "response.create"}))]
    }

    pub(super) fn close(&mut self) -> String {
        self.event(json!({"type": "session.close"}))
    }
}

/// `text` in pieces of at most [`INSTRUCTION`] bytes, cut at white space where there is some.
fn pieces(text: &str) -> Vec<&str> {
    let mut rest = text.trim();
    let mut pieces = Vec::new();
    while rest.len() > INSTRUCTION {
        let most = rest.floor_char_boundary(INSTRUCTION);
        // White space right after the piece is as good as in it.
        let look = rest.ceil_char_boundary(most + 1);
        let cut = rest[..look].rfind(char::is_whitespace).filter(|&at| at > 0).unwrap_or(most);
        pieces.push(rest[..cut].trim_end());
        rest = rest[cut..].trim_start();
    }
    if !rest.is_empty() {
        pieces.push(rest);
    }
    pieces
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn function_call(item: &Value) -> ServerEvent {
        let done = json!({"type": "response.output_item.done", "item": item});
        ServerEvent::read(&json!({"type": "response.event", "delegation_id": "item_1", "event": done}).to_string())
    }

    #[test]
    fn a_note_is_cut_between_characters_and_a_broken_one_is_empty() {
        let end = |arguments: &str| match function_call(&json!({"type": "function_call", "name": "end_call", "arguments": arguments})) {
            ServerEvent::EndCall { note } => note,
            other => format!("{other:?}"),
        };
        assert_eq!(end(r#"{"note": " Took a parcel "}"#), "Took a parcel");
        assert_eq!(end(&json!({"note": "é👋".repeat(400)}).to_string()), "é👋".repeat(250));
        for broken in ["", "{", "[]", "{}", r#"{"note": 7}"#, r#"{"note": null}"#] {
            assert_eq!(end(broken), "", "{broken}");
        }
    }

    #[test]
    fn whatever_the_service_sends_is_read_or_left() {
        for odd in ["", "[", "7", "null", "[]", "{}", r#"{"type": 3}"#, r#"{"type": "response.event"}"#, r#"{"type": "session.updated"}"#] {
            assert_eq!(ServerEvent::read(odd), ServerEvent::Other, "{odd}");
        }
        let blank = json!({"type": "session.output_transcript.delta", "delta": " "}).to_string();
        assert_eq!(ServerEvent::read(&blank), ServerEvent::Other);
        assert_eq!(ServerEvent::read(r#"{"type": "session.closed"}"#), ServerEvent::Closed { reason: String::new(), used: None });
        assert_eq!(function_call(&json!({"type": "message"})), ServerEvent::Other);
    }

    #[test]
    fn usage_is_read_when_it_makes_sense() {
        let used = |usage: Value| ServerEvent::read(&json!({"type": "session.usage.updated", "usage": usage}).to_string());
        assert_eq!(used(json!({"seconds": 12})), ServerEvent::Used(Duration::from_secs(12)));
        assert_eq!(used(json!({"seconds": 12.5})), ServerEvent::Used(Duration::from_millis(12_500)));
        for odd in
            [json!(null), json!({}), json!({"seconds": "12"}), json!({"seconds": -1}), json!({"seconds": 1e300}), json!({"seconds": 1e9})]
        {
            assert_eq!(used(odd.clone()), ServerEvent::Other, "{odd}");
        }

        let done = |response: Value| {
            let event = json!({"type": "response.completed", "response": response});
            ServerEvent::read(&json!({"type": "response.event", "event": event}).to_string())
        };
        let usage =
            json!({"input_tokens": 100, "input_tokens_details": {"cached_tokens": 60, "cache_write_tokens": 30}, "output_tokens": 7});
        let tokens = Tokens { input: 10, cached_input: 60, cache_write: 30, output: 7 };
        assert_eq!(done(json!({"id": "resp_1", "usage": usage})), ServerEvent::Thought { response: "resp_1".into(), tokens });
        let absurd = json!({"input_tokens": u64::MAX, "output_tokens": 1});
        for odd in [
            json!(null),
            json!({"id": "resp_1"}),
            json!({"id": "resp_1", "usage": {"input_tokens": 1}}),
            json!({"usage": usage}),
            json!({"id": "resp_1", "usage": absurd}),
        ] {
            assert_eq!(done(odd.clone()), ServerEvent::Working(false), "{odd}");
        }
    }

    #[test]
    fn only_something_like_a_code_is_logged() {
        let error = |code: &str| ServerEvent::read(&json!({"type": "error", "error": {"code": code, "message": "words"}}).to_string());
        assert_eq!(error("tool_outputs_required"), ServerEvent::Error("tool_outputs_required".into()));
        for bad in ["", "the visitor said hello", "a\nb", &"x".repeat(65)] {
            assert_eq!(error(bad), ServerEvent::Error("unknown".into()));
        }
    }

    #[test]
    fn a_long_text_is_cut_at_white_space_and_loses_no_word() {
        let text = "Tell the visitor that nobody is home. ".repeat(100);
        let cut = pieces(&text);
        assert!(cut.len() > 1 && cut.iter().all(|p| p.len() <= INSTRUCTION), "{cut:?}");
        assert!(cut.iter().flat_map(|p| p.split_whitespace()).eq(text.split_whitespace()));

        let word = "é".repeat(INSTRUCTION);
        let cut = pieces(&word);
        assert!(cut.iter().all(|p| p.len() <= INSTRUCTION));
        assert_eq!(cut.concat(), word);
        assert_eq!(pieces(&format!("{} b", "a".repeat(INSTRUCTION))).len(), 2);
        assert_eq!(pieces(" \n "), Vec::<&str>::new());
    }

    #[test]
    fn every_message_has_an_id_of_its_own() {
        let mut events = ClientEvents::default();
        let mut sent = events.instructions("hello");
        sent.extend(events.no_such_function("call_1"));
        sent.push(events.close());
        let sent: Vec<Value> = sent.iter().map(|e| serde_json::from_str(e).unwrap()).collect();
        assert_eq!(
            sent[0],
            json!({"type": "session.instructions.append", "event_id": "runner_1", "content": "hello", "delegation_id": null})
        );
        assert_eq!(sent[1]["item"]["call_id"], "call_1");
        let ids: std::collections::HashSet<_> = sent.iter().map(|e| e["event_id"].to_string()).collect();
        assert_eq!(ids.len(), 4);
    }
}
