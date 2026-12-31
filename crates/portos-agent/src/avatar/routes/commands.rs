//! The avatar's POST commands and tray actions.

use std::time::Duration;

use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::time::timeout;

use super::super::{AvatarRequest, JSON, Shared, TEXT, WAKE_TIMEOUT, call_timeout, http, line, readings};
use super::Done;
use http::{Head, ReadError};

/// The POST routes: read the body, hand the request to the worker.
pub(super) async fn command(stream: &mut TcpStream, shared: &Shared, head: &mut Head) -> Done {
    let body = match http::read_body(stream, head).await {
        Ok(body) => body,
        Err(ReadError::Gone) => return Done::Close,
        Err(ReadError::Bad) => {
            http::status(stream, 400).await;
            return Done::Respond;
        }
        Err(ReadError::TooLarge) => {
            http::status(stream, 413).await;
            return Done::Respond;
        }
    };
    if answer(stream, shared, &head.path, &body).await || line::answer(stream, shared, &head.path, &body).await {
        return Done::Respond;
    }
    let request = match head.path.as_str() {
        "/v1/ended" => match body.trim_ascii() {
            b"" => AvatarRequest::Ended,
            b"hang-up" => AvatarRequest::HangUp,
            id if id.starts_with(b"s-") && id.len() <= 24 && id[2..].iter().all(u8::is_ascii_digit) => {
                AvatarRequest::StreamEnded(String::from_utf8_lossy(id).into_owned())
            }
            _ => {
                http::status(stream, 400).await;
                return Done::Respond;
            }
        },
        "/v1/call-text" => {
            let Some(id) = std::str::from_utf8(body.trim_ascii()).ok().and_then(|id| id.parse().ok()) else {
                http::status(stream, 400).await;
                return Done::Respond;
            };
            AvatarRequest::CallTextSent(id)
        }
        "/v1/call-up" => AvatarRequest::CallUp,
        "/v1/dismissed" => AvatarRequest::Dismissed,
        "/v1/speaking" => match body.trim_ascii() {
            b"1" => AvatarRequest::Speaking(true),
            b"0" => AvatarRequest::Speaking(false),
            _ => {
                http::status(stream, 400).await;
                return Done::Respond;
            }
        },
        _ => {
            call(stream, shared, body).await;
            return Done::Respond;
        }
    };
    let status = if shared.forward(request).await { 204 } else { 503 };
    http::status(stream, status).await;
    Done::Respond
}

/// `POST /v1/readings` with a subtitle line as UTF-8 text: 200 with its
/// [`readings::Line`] as JSON; 400 for text that is not UTF-8, 413 for more
/// than [`readings::MAX_TEXT`] bytes.
pub(super) async fn readings_post(stream: &mut TcpStream, head: &mut Head) -> Done {
    if head.content_length > readings::MAX_TEXT {
        http::status(stream, 413).await;
        return Done::Respond;
    }
    let body = match http::read_body(stream, head).await {
        Ok(body) => body,
        Err(ReadError::Gone) => return Done::Close,
        Err(ReadError::Bad) => {
            http::status(stream, 400).await;
            return Done::Respond;
        }
        Err(ReadError::TooLarge) => {
            http::status(stream, 413).await;
            return Done::Respond;
        }
    };
    let Ok(text) = std::str::from_utf8(&body) else {
        http::status(stream, 400).await;
        return Done::Respond;
    };
    match serde_json::to_vec(&readings::line(text)) {
        Ok(json) => http::respond(stream, 200, Some(JSON), &json, false).await,
        Err(_) => http::status(stream, 500).await,
    }
    Done::Respond
}

/// How long the page waits for the tray (two `portos-tray` runs, or three).
const TRAY_TIMEOUT: Duration = Duration::from_secs(35);

/// Uses the same authenticated connection as the menu and returns the snapshot only on demand.
pub(super) async fn tasks(stream: &mut TcpStream, shared: &Shared, head: &Head) -> Done {
    let (reply, answer) = oneshot::channel();
    let cursor = http::query_param(&head.query, "cursor").map(str::to_owned);
    let result = async { if shared.forward(AvatarRequest::Tasks { cursor, reply }).await { answer.await.ok() } else { None } };
    let (status, body) = match timeout(Duration::from_secs(11), result).await {
        Ok(Some(Ok(value))) => (200, value),
        Ok(Some(Err(error))) => (503, serde_json::json!({ "error": error })),
        _ => {
            let error =
                crate::settings::typed(portos_jsonrpc::error_codes::UNAVAILABLE, crate::wifedive::UNREACHABLE, "the droid did not answer");
            (503, serde_json::json!({ "error": error }))
        }
    };
    http::respond(stream, status, Some(JSON), body.to_string().as_bytes(), false).await;
    Done::Respond
}

/// `GET /v1/tray`: 200 with the [`crate::tray::TrayStatus`] JSON. `POST
/// /v1/tray` with `choose-agent`, `settings`, `setup` or
/// `start-at-sign-in on|off`: 200
/// with the status after it, 409 with the reason when it did not happen
/// (no tray, none running), 400 for another body, 503 when the worker is
/// gone or the tray does not answer.
pub(super) async fn tray(stream: &mut TcpStream, shared: &Shared, head: &mut Head, post: bool) -> Done {
    let action = if post {
        let body = match http::read_body(stream, head).await {
            Ok(body) => body,
            Err(ReadError::Gone) => return Done::Close,
            Err(ReadError::Bad | ReadError::TooLarge) => {
                http::status(stream, 400).await;
                return Done::Respond;
            }
        };
        let Some(action) = std::str::from_utf8(&body).ok().and_then(crate::tray::TrayAction::parse) else {
            http::respond(stream, 400, Some(TEXT), b"unknown tray action", false).await;
            return Done::Respond;
        };
        Some(action)
    } else {
        None
    };
    let (reply, taken) = oneshot::channel();
    if !shared.forward(AvatarRequest::Tray { action, reply }).await {
        http::respond(stream, 503, Some(TEXT), b"the agent is not running", false).await;
        return Done::Respond;
    }
    match timeout(TRAY_TIMEOUT, taken).await {
        Ok(Ok(Ok(status))) => {
            let body = serde_json::to_vec(&status).unwrap_or_default();
            http::respond(stream, 200, Some(JSON), &body, false).await;
        }
        Ok(Ok(Err(reason))) => http::respond(stream, 409, Some(TEXT), reason.as_bytes(), false).await,
        _ => http::respond(stream, 503, Some(TEXT), b"the tray is not answering", false).await,
    }
    Done::Respond
}

/// `POST /v1/call`: relays the SDP offer and answers with the worker's SDP.
async fn call(stream: &mut TcpStream, shared: &Shared, body: Vec<u8>) {
    let Ok(sdp) = String::from_utf8(body) else {
        http::status(stream, 400).await;
        return;
    };
    if sdp.trim().is_empty() {
        http::status(stream, 400).await;
        return;
    }
    let (reply, answer) = oneshot::channel();
    if !shared.forward(AvatarRequest::Call { sdp, reply }).await {
        http::respond(stream, 503, Some(TEXT), b"the agent is not running", false).await;
        return;
    }
    let answer = tokio::select! {
        () = shared.stopped() => Err("the avatar server stopped".to_owned()),
        answer = timeout(call_timeout(), answer) => match answer {
            Ok(Ok(answer)) => answer,
            Ok(Err(_)) => Err("the agent dropped the call".to_owned()),
            Err(_) => Err("the agent did not answer the call in time".to_owned()),
        },
    };
    match answer {
        Ok(sdp) => http::respond(stream, 200, Some("application/sdp"), sdp.as_bytes(), false).await,
        Err(error) => http::respond(stream, 502, Some(TEXT), error.as_bytes(), false).await,
    }
}

async fn answer(stream: &mut TcpStream, shared: &Shared, path: &str, body: &[u8]) -> bool {
    match path {
        "/v1/wake" => wake(stream, shared, body).await,
        "/v1/hotkey" => {
            let status = match serde_json::from_slice(body) {
                Ok(report) => {
                    if shared.forward(AvatarRequest::Hotkey(report)).await {
                        204
                    } else {
                        503
                    }
                }
                Err(_) => 400,
            };
            http::status(stream, status).await;
        }
        _ => return false,
    }
    true
}

/// `POST /v1/wake`: 204 when the droid takes the click, 409 with the
/// reason when it cannot (Codex not ready, setting up), 503 when the worker
/// is gone. While Codex starts, the answer waits for it, 8 s at most.
async fn wake(stream: &mut TcpStream, shared: &Shared, body: &[u8]) {
    let press = if body.is_empty() {
        None
    } else if let Ok(press) = serde_json::from_slice(body) {
        Some(press)
    } else {
        http::status(stream, 400).await;
        return;
    };
    let (reply, taken) = oneshot::channel();
    if !shared.forward(AvatarRequest::Wake { press, reply }).await {
        http::respond(stream, 503, Some(TEXT), b"the agent is not running", false).await;
        return;
    }
    match timeout(WAKE_TIMEOUT, taken).await {
        Ok(Ok(Ok(()))) => http::status(stream, 204).await,
        Ok(Ok(Err(reason))) => http::respond(stream, 409, Some(TEXT), reason.as_bytes(), false).await,
        _ => http::respond(stream, 503, Some(TEXT), b"the agent is not answering", false).await,
    }
}
