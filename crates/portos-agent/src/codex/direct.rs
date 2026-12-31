//! Handle direct speech, screen observations and sentence-by-sentence replies.

pub(super) mod delegate;
use super::calls::bounded;
use super::tools::brain_event;
use super::{BrainEvent, CODEX_LOST, Duration, Owner, Value, error_codes, json, typed};
use codex_jsonrpc::Message;
use tokio::time::Instant;

impl Owner {
    /// A delayed answer has no call ID. Retire the direct thread with its call
    /// so even an answer arriving during the next call cannot be spoken.
    pub(super) fn reset_direct(&mut self) {
        if self.direct_call.take().is_some() {
            self.thread = None;
        }
        self.turn_running = false;
        self.turn = None;
        self.turn_fresh = false;
        self.replaced = None;
        self.pending_line = None;
        self.inbox.set(None);
        self.lines.clear();
        self.writing = Writing::default();
        self.screen_session = None;
    }

    fn track_turn(&mut self, method: &str, params: &Value) -> Option<Spoken> {
        let turn_id = || params.pointer("/turn/id").and_then(Value::as_str).map(str::to_owned);
        let mut resumed = None;
        match method {
            "turn/started" => {
                self.turn_running = true;
                self.turn = turn_id();
                self.turn_fresh = true;
            }
            "turn/completed" => {
                self.turn_running = false;
                self.turn = None;
                if self.replaced.is_some() && self.replaced == turn_id() {
                    self.replaced = None;
                    if self.inbox.enabled() && params.pointer("/turn/status").and_then(Value::as_str) != Some("interrupted") {
                        // An acknowledged interrupt can race a completed turn.
                        // Do not hand the same work to the other provider.
                        self.direct_warning("The voice handoff may already have acted. Check the result before asking again.");
                    } else {
                        resumed = self.pending_line.take();
                    }
                }
            }
            _ => {}
        }
        resumed
    }

    /// Keeps the state a direct call needs from Codex's `message`: whether
    /// a turn runs, and whether the call is still up. During a direct call,
    /// what the brain should hear or say: a line the user said, or a
    /// message the brain wrote.
    pub(super) fn watch(&mut self, message: &Message) -> Option<(String, Heard)> {
        let Message::Notification { method, params, .. } = message else { return None };
        let thread = self.direct_call.clone()?;
        if params.get("threadId").and_then(Value::as_str) != Some(thread.as_str()) {
            return None;
        }
        if matches!(brain_event(message), Some(BrainEvent::CallClosed { .. })) {
            self.reset_direct();
            return None;
        }
        if let Some(line) = self.track_turn(method, params) {
            return Some((thread, Heard::User(line)));
        }
        if let Some(BrainEvent::Transcript { role, text }) = brain_event(message)
            && role == "user"
            && !text.trim().is_empty()
        {
            // GPT-Live handed this line over already, sooner.
            return self.lines.first_time(&text, Source::Transcript).then_some((thread, Heard::User(Spoken::new(text))));
        }
        if !self.inbox.enabled()
            && method == "item/agentMessage/delta"
            && let (Some(item), Some(delta)) = (params.get("itemId").and_then(Value::as_str), params.get("delta").and_then(Value::as_str))
        {
            return self.writing.wrote(item, delta).map(|said| (thread, Heard::Brain(said)));
        }
        if !self.inbox.enabled()
            && method == "item/completed"
            && params.pointer("/item/type").and_then(Value::as_str) == Some("agentMessage")
            && let Some(text) = params.pointer("/item/text").and_then(Value::as_str)
        {
            let item = params.pointer("/item/id").and_then(Value::as_str).unwrap_or_default();
            return self.writing.done(item, text).map(|rest| (thread, Heard::Brain(rest)));
        }
        if method == "item/started" && params.pointer("/item/type").and_then(Value::as_str) == Some("userMessage") {
            let fresh = std::mem::take(&mut self.turn_fresh);
            let line = params.pointer("/item/content/0/text").and_then(Value::as_str).and_then(delegated_line);
            if let Some(line) = line {
                eprintln!("codex note: GPT-Live handed a line to the brain during a direct call");
                let first = self.lines.first_time(&line, Source::HandOff);
                // A turn Codex started for the hand-off alone: it runs again
                // with the window in front, or not at all when the line was
                // heard already.
                if let Some(turn) = self.turn.clone().filter(|_| fresh && (self.inbox.enabled() || self.direct_screen || !first)) {
                    return Some((thread, Heard::Replace { turn, line: first.then(|| Spoken::new(line)) }));
                }
            }
        }
        None
    }

    /// Retire the thread and its deduplication state together. A later
    /// transcript from this call can never retry the action.
    fn direct_warning(&mut self, message: &'static str) {
        self.reset_direct();
        let error = typed(error_codes::OUTCOME_UNKNOWN, CODEX_LOST, message);
        let _ = self.forward.send(BrainEvent::DirectFailed(error));
    }

    /// A direct call's [`Heard`]: the user's line goes to the brain, as a
    /// new turn or, while one runs, as input it reads before its next step
    /// (`thread/inject_items`, which does not stop the step); the brain's
    /// message goes to GPT-Live to say (`thread/realtime/appendSpeech`).
    pub(super) async fn hear(&mut self, thread: &str, heard: Heard) {
        // Drop the agent and any queued work before even waiting for the
        // interruption of a Codex handoff carrying a spoken stop command.
        let control = self.preempt(&heard);
        if let Heard::Replace { turn, line } = &heard {
            if let Err(e) = self.append("turn/interrupt", &json!({"threadId": thread, "turnId": turn})).await {
                eprintln!("codex note: direct turn/interrupt failed ({})", e.code);
                self.direct_warning("Could not stop the voice handoff. It may already have acted. Check the result before asking again.");
                // Codex may still be executing that turn. Retire the worker
                // and its children without ever resubmitting the handoff.
                self.late = Some("turn/interrupt");
                return;
            }
            self.replaced = Some(turn.clone());
            if control.is_none() {
                self.pending_line.clone_from(line);
                return;
            }
        }
        let hang_up = control.as_ref().is_some_and(|answer| answer.hang_up);
        let heard = control.map_or(heard, |answer| Heard::Brain(answer.text));
        if self.inbox.enabled()
            && let Heard::User(line) = heard
        {
            self.enqueue(line);
            return;
        }
        let seen = match &heard {
            Heard::User(_) if self.direct_screen => self.front_window(thread).await,
            _ => None,
        };
        let (method, params) = match &heard {
            Heard::User(Spoken { text, .. }) if self.turn_running => {
                let mut content = vec![json!({"type": "input_text", "text": text})];
                if let Some(seen) = &seen {
                    content.push(json!({"type": "input_text", "text": seen.note}));
                    content.push(json!({"type": "input_image", "image_url": seen.image}));
                }
                ("thread/inject_items", json!({"threadId": thread, "items": [{"type": "message", "role": "user", "content": content}]}))
            }
            Heard::User(Spoken { text, .. }) => {
                let mut input = vec![json!({"type": "text", "text": text})];
                if let Some(seen) = &seen {
                    input.push(json!({"type": "text", "text": seen.note}));
                    input.push(json!({"type": "image", "url": seen.image}));
                }
                ("turn/start", json!({"threadId": thread, "input": input}))
            }
            Heard::Brain(text) => ("thread/realtime/appendSpeech", json!({"threadId": thread, "text": bounded(text)})),
            Heard::Replace { .. } => return,
        };
        // A second line heard before Codex says the turn started joins it.
        if method == "turn/start" {
            self.turn_running = true;
        }
        let r = self.append(method, &params).await;
        match self.noted(method, r) {
            Ok(()) => {
                eprintln!("codex note: direct {method}");
                if hang_up {
                    let _ = self.forward.send(BrainEvent::HangUp);
                }
            }
            Err(e) => {
                eprintln!("agent: direct call: {method} failed ({})", e.code);
                if method == "thread/realtime/appendSpeech" {
                    self.direct_warning(
                        "The voice call could not deliver the answer. An action may have completed. Check before asking again.",
                    );
                    // The failed thread has already been detached. Close its
                    // live transport explicitly unless a restart will do it.
                    if self.late.is_none() {
                        const STOP: &str = "thread/realtime/stop";
                        let stopped = self.append(STOP, &json!({"threadId": thread})).await;
                        let _ = self.noted(STOP, stopped);
                    }
                } else if e.code == error_codes::OUTCOME_UNKNOWN {
                    self.reset_direct();
                    let _ = self.forward.send(BrainEvent::DirectFailed(e));
                } else if method == "turn/start" {
                    self.turn_running = false;
                }
            }
        }
    }
}

impl Owner {
    /// The window in front, observed through Codex's own `portos` MCP
    /// server (`mcpServer/tool/call`), so the computer-use plugin's
    /// allowlist and consent apply as to any tool call of the brain's. One
    /// session serves the call; an expired one is replaced once. `None`
    /// when it cannot be had within [`SCREEN_TIMEOUT`] (nothing allowed in
    /// front, no computer-use instance): the line goes on alone.
    async fn front_window(&mut self, thread: &str) -> Option<Seen> {
        let started = Instant::now();
        for _ in 0..2 {
            let session = if let Some(s) = self.screen_session.clone() {
                s
            } else {
                let r = self.control(thread, "computer-use/start-session", json!({})).await?;
                let s = find_str(&r.body, "sessionId")?.to_owned();
                self.screen_session = Some(s.clone());
                s
            };
            let r = self.control(thread, "computer-use/observe", json!({"sessionId": session})).await?;
            if r.error.contains("SESSION_EXPIRED") {
                self.screen_session = None;
                continue;
            }
            let (Some(image), Some(observation)) = (r.image, find_str(&r.body, "observationId")) else {
                eprintln!("codex note: direct screen: no window");
                return None;
            };
            let window = find_str(&r.body, "windowId").unwrap_or_default();
            let title = find_str(&r.body, "title").unwrap_or_default();
            eprintln!("codex note: direct screen in {} ms", started.elapsed().as_millis());
            return Some(Seen {
                note: format!(
                    "(The window in front as this was said, titled {title:?}, with computer-use sessionId {session:?}, \
                     observationId {observation:?}, windowId {window:?}:)"
                ),
                image,
            });
        }
        None
    }

    /// The `portos` MCP server's `control` tool, to the `computer` route.
    async fn control(&mut self, thread: &str, message: &str, body: Value) -> Option<ToolAnswer> {
        const METHOD: &str = "mcpServer/tool/call";
        let params = json!({"threadId": thread, "server": "portos", "tool": "control",
            "arguments": {"target": "computer", "message": message, "body": body}});
        let id = self.io.begin_request(METHOD, &params).ok()?;
        let Ok(reply) = tokio::time::timeout(SCREEN_TIMEOUT, self.io.wait_reply_detailed(&id)).await else {
            self.io.cancel(&id);
            eprintln!("codex note: direct screen: {message} timed out");
            return None;
        };
        let Ok(result) = reply else {
            eprintln!("codex note: direct screen: {message} failed");
            return None;
        };
        Some(ToolAnswer::from_mcp(&result))
    }
}

/// How long [`Owner::front_window`] waits for each tool call.
const SCREEN_TIMEOUT: Duration = Duration::from_millis(1500);

/// The window in front, for the brain ([`Owner::front_window`]).
struct Seen {
    /// What the picture is, with the IDs to act on it.
    note: String,
    /// A `data:` URL.
    image: String,
}

/// A `control` tool result: the route's answer, its image, and the error
/// text of a failed call.
#[derive(Debug, Default, PartialEq)]
struct ToolAnswer {
    body: Value,
    image: Option<String>,
    error: String,
}

impl ToolAnswer {
    fn from_mcp(result: &Value) -> Self {
        let mut answer = Self::default();
        let failed = result.get("isError").and_then(Value::as_bool).unwrap_or(false);
        for block in result.get("content").and_then(Value::as_array).into_iter().flatten() {
            match block.get("type").and_then(Value::as_str) {
                Some("text") => {
                    let text = block.get("text").and_then(Value::as_str).unwrap_or_default();
                    if failed {
                        answer.error = text.chars().take(300).collect();
                    } else if let Ok(v) = serde_json::from_str(text) {
                        answer.body = v;
                    }
                }
                Some("image") => {
                    let mime = block.get("mimeType").and_then(Value::as_str).unwrap_or("image/png");
                    if let Some(data) = block.get("data").and_then(Value::as_str) {
                        answer.image = Some(format!("data:{mime};base64,{data}"));
                    }
                }
                _ => {}
            }
        }
        answer
    }
}

/// The first value under `key` anywhere in `v`.
fn find<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(m) => m.get(key).or_else(|| m.values().find_map(|x| find(x, key))),
        Value::Array(a) => a.iter().find_map(|x| find(x, key)),
        _ => None,
    }
}

fn find_str<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    find(v, key).and_then(Value::as_str)
}

/// A handoff may wait for interruption acknowledgement or an earlier job.
/// Neither wait can turn old instructions into a new request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Spoken {
    text: String,
    requested: std::time::Instant,
}

impl Spoken {
    fn new(text: String) -> Self {
        Self { text, requested: std::time::Instant::now() }
    }
}

/// What a direct call passes on ([`Owner::watch`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Heard {
    /// A line the user said, for the brain.
    User(Spoken),
    /// A message the brain wrote, for GPT-Live to say.
    Brain(String),
    /// A turn Codex started for a line GPT-Live handed over: it is
    /// interrupted, and the line, if any, heard again when it ends.
    Replace { turn: String, line: Option<Spoken> },
}

/// Where a line the user said came from ([`Lines`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Source {
    /// GPT-Live's transcript of the user (`thread/realtime/transcript/done`).
    Transcript,
    /// GPT-Live's hand-off of it (`<realtime_delegation>`), which often
    /// comes seconds before the transcript.
    HandOff,
}

/// The lines a direct call passed to the brain lately, so that the same
/// line, coming once as a hand-off and once as a transcript, is heard once.
#[derive(Default)]
pub(super) struct Lines(Vec<(String, Source, Instant)>);

impl Lines {
    /// How long a line waits for its other copy: GPT-Live may write the
    /// user's transcript only after it has said the brain's answer, half a
    /// minute or more after it handed the line over.
    const PAIRED_WITHIN: Duration = Duration::from_secs(90);

    /// Whether `line` is new: not the other copy of one heard lately (which
    /// is then forgotten, so the user may say it again).
    fn first_time(&mut self, line: &str, from: Source) -> bool {
        let key = same_words(line);
        self.0.retain(|(_, _, at)| at.elapsed() < Self::PAIRED_WITHIN);
        if let Some(i) = self.0.iter().position(|(k, src, _)| *k == key && *src != from) {
            self.0.remove(i);
            return false;
        }
        self.0.push((key, from, Instant::now()));
        true
    }

    fn clear(&mut self) {
        self.0.clear();
    }
}

/// `text` in lower case, words only, so two transcripts of a line match.
fn same_words(text: &str) -> String {
    text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_lowercase).collect::<Vec<_>>().join(" ")
}

/// The user's line in the message Codex makes of a GPT-Live hand-off
/// (`<realtime_delegation><input>…</input>…`).
fn delegated_line(text: &str) -> Option<String> {
    let rest = text.trim_start().strip_prefix("<realtime_delegation>")?;
    let start = rest.find("<input>")? + "<input>".len();
    let len = rest[start..].find("</input>")?;
    let line = rest[start..start + len]
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&");
    (!line.trim().is_empty()).then_some(line)
}
/// The brain's message as it is written: each finished sentence is said at
/// once, so the first one is heard before the message ends.
#[derive(Default)]
pub(super) struct Writing {
    item: String,
    text: String,
    /// How much of `text` was said.
    said: usize,
}

impl Writing {
    /// `delta` of message `item` was written: the sentences it finished.
    fn wrote(&mut self, item: &str, delta: &str) -> Option<String> {
        if self.item != item {
            *self = Self { item: item.to_owned(), ..Self::default() };
        }
        self.text.push_str(delta);
        let end = sentences_end(&self.text[self.said..])? + self.said;
        let said = self.text[self.said..end].trim().to_owned();
        self.said = end;
        (!said.is_empty()).then_some(said)
    }

    /// Message `item` is done as `text`: what of it was not said yet.
    fn done(&mut self, item: &str, text: &str) -> Option<String> {
        let said = if self.item == item && text.starts_with(&self.text[..self.said]) { self.said } else { 0 };
        *self = Self::default();
        let rest = text[said..].trim();
        (!rest.is_empty()).then(|| rest.to_owned())
    }
}

/// Where the last finished sentence of `text` ends: after a `.`, `!`, `?`
/// or `:` and the space that follows it, or after a line break. A full stop
/// with no space after it yet (`3.5`, or a sentence still being written)
/// is not an end.
fn sentences_end(text: &str) -> Option<usize> {
    let mut end = None;
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let next = chars.peek().map(|&(_, n)| n);
        if c == '\n' || (matches!(c, '.' | '!' | '?' | ':') && next.is_some_and(char::is_whitespace)) {
            end = Some(i + c.len_utf8());
        }
    }
    end
}

#[cfg(test)]
mod tests;
