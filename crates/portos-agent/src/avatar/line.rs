//! The input line under the droid (`assets/inputline.js`). The Wifedive
//! call link handles all three commands. A local delegate uses session-
//! scoped `/v1/say` and `/v1/stop`, with Talk opening a voice call explicitly.

use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::time::timeout;

use super::{AvatarRequest, SAY_TIMEOUT, Shared, http};

/// The most bytes of typed text `/v1/say` takes.
pub const MAX_SAY: usize = 4096;

/// The input line in [`super::Frame::line`].
#[derive(Debug, Clone, Copy, PartialEq, Default, serde::Serialize)]
pub struct Line {
    /// For local tasks, the page echoes the current scope. It changes on
    /// both opening and closing a session, including between idle frames.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<u64>,
    /// The microphone is on: the line shows the level meter and Stop
    /// instead of the microphone.
    pub mic: bool,
    /// The microphone's level, 0 (silence) to 1. The meter sits still at 0
    /// and moves only as this changes.
    pub level: f32,
    /// The worker requesting the optional Windows shortcut. Absence releases it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hotkey_worker: Option<u32>,
    /// The requested Windows modifier bits and virtual key.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hotkey_chord: Option<[u8; 2]>,
}

/// A line command, read from its path and body.
#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    /// `/v1/say`: the typed text, trimmed.
    Say(String),
    /// `/v1/mic`: the microphone on or off.
    Mic(bool),
    /// `/v1/stop`: end the call.
    Stop,
}

/// Why a line command's body is refused.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    /// 400: not text, empty, or not `on`/`off`.
    Bad,
    /// 413: more than [`MAX_SAY`] bytes of text.
    TooLarge,
}

/// The command a POST to `path` with `body` is; `None` when `path` is not
/// one of the line's.
#[must_use]
pub fn request(path: &str, body: &[u8]) -> Option<Result<Command, Refused>> {
    Some(match path {
        "/v1/say" => say(body),
        "/v1/mic" => match body.trim_ascii() {
            b"on" => Ok(Command::Mic(true)),
            b"off" => Ok(Command::Mic(false)),
            _ => Err(Refused::Bad),
        },
        "/v1/stop" => Ok(Command::Stop),
        _ => return None,
    })
}

/// Answers a POST to one of the line's paths: 204 once the worker has it
/// (for `/v1/say`, once the text went into the call), 400 or 413 for a
/// refused body, 503 when the worker is gone or did not send the text.
/// False, with nothing sent, when `path` is not one of the line's.
pub(super) async fn answer(stream: &mut TcpStream, shared: &Shared, head: &http::Head, body: &[u8]) -> bool {
    let Some(command) = request(&head.path, body) else { return false };
    let scope = http::query_param(&head.query, "line");
    let status = match command {
        Ok(command) if let Some(scope) = scope => local(shared, scope, command).await,
        Ok(Command::Say(text)) => said(shared, text).await,
        Ok(Command::Mic(on)) => forwarded(shared.forward(AvatarRequest::Mic { on }).await),
        Ok(Command::Stop) => forwarded(shared.forward(AvatarRequest::Stop).await),
        Err(Refused::Bad) => 400,
        Err(Refused::TooLarge) => 413,
    };
    http::status(stream, status).await;
    true
}

async fn local(shared: &Shared, scope: &str, command: Command) -> u16 {
    let Ok(scope) = scope.parse() else { return 400 };
    let (reply, accepted) = oneshot::channel();
    if !shared.forward(AvatarRequest::LocalLine { scope, command, reply }).await {
        return 503;
    }
    match timeout(super::FORWARD_TIMEOUT, accepted).await {
        Ok(Ok(true)) => 204,
        Ok(Ok(false)) => 409,
        _ => 503,
    }
}

fn forwarded(ok: bool) -> u16 {
    if ok { 204 } else { 503 }
}

/// `/v1/say`'s status: 204 when the worker sent the text into the call,
/// 503 when it did not (it shows why on the error card) or did not answer
/// within [`SAY_TIMEOUT`], so the page keeps the text.
async fn said(shared: &Shared, text: String) -> u16 {
    let (reply, sent) = oneshot::channel();
    if !shared.forward(AvatarRequest::Say { text, reply }).await {
        return 503;
    }
    forwarded(matches!(timeout(SAY_TIMEOUT, sent).await, Ok(Ok(true))))
}

/// `/v1/say`: the typed text, trimmed; it must be UTF-8 and not blank.
fn say(body: &[u8]) -> Result<Command, Refused> {
    if body.len() > MAX_SAY {
        return Err(Refused::TooLarge);
    }
    let text = std::str::from_utf8(body).map_err(|_| Refused::Bad)?.trim();
    if text.is_empty() {
        return Err(Refused::Bad);
    }
    Ok(Command::Say(text.to_owned()))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]
    use super::*;

    fn req(path: &str, body: &[u8]) -> Result<Command, Refused> {
        request(path, body).unwrap()
    }

    #[test]
    fn say_takes_trimmed_text() {
        assert_eq!(req("/v1/say", " play C E G \n".as_bytes()), Ok(Command::Say("play C E G".into())));
        assert_eq!(req("/v1/say", "joue « do mi sol »".as_bytes()), Ok(Command::Say("joue « do mi sol »".into())));
    }

    #[test]
    fn say_refuses_blank_binary_and_oversized_text() {
        assert_eq!(req("/v1/say", b"").unwrap_err(), Refused::Bad);
        assert_eq!(req("/v1/say", b"  \n").unwrap_err(), Refused::Bad);
        assert_eq!(req("/v1/say", &[0xff, 0xfe]).unwrap_err(), Refused::Bad);
        assert_eq!(req("/v1/say", &vec![b'a'; MAX_SAY + 1]).unwrap_err(), Refused::TooLarge);
        assert!(req("/v1/say", &vec![b'a'; MAX_SAY]).is_ok());
    }

    #[test]
    fn mic_is_on_or_off() {
        assert_eq!(req("/v1/mic", b"on"), Ok(Command::Mic(true)));
        assert_eq!(req("/v1/mic", b"off\n"), Ok(Command::Mic(false)));
        assert_eq!(req("/v1/mic", b"maybe").unwrap_err(), Refused::Bad);
        assert_eq!(req("/v1/mic", b"").unwrap_err(), Refused::Bad);
    }

    #[test]
    fn stop_takes_any_body_and_other_paths_are_not_the_lines() {
        assert_eq!(req("/v1/stop", b""), Ok(Command::Stop));
        assert!(request("/v1/wake", b"").is_none());
        assert!(request("/v1/sayx", b"hi").is_none());
    }

    #[test]
    fn a_line_is_sent_as_mic_and_level() {
        let line = Line { mic: true, level: 0.5, ..Line::default() };
        assert_eq!(serde_json::to_value(line).unwrap(), serde_json::json!({"mic": true, "level": 0.5}));
        assert_eq!(serde_json::to_value(Line::default()).unwrap(), serde_json::json!({"mic": false, "level": 0.0}));
    }
}
