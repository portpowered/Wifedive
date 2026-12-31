//! Route authenticated requests from the avatar webview.

mod commands;

use std::path::Path;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{broadcast, oneshot};
use tokio::time::{Instant, interval_at, timeout};

use super::{
    A2UI_SCRIPT, A2UI_STYLE, AvatarRequest, CALL_BUTTON, CAPTIONS, CHARACTERS, CSS, ERROR_CARD, ERRORS, FILE_TIMEOUT, FONT,
    FORWARD_TIMEOUT, Frame, GLTF_BINARY, HTML, ICO, ICON, INPUT_LINE, JAVASCRIPT, JSON, KEEPALIVE, LINGER, MAX_PICTURE, OUTLINE, PAGE,
    PERF_PANEL, PNG, SCRIPT, STYLE, SUBTITLES, Shared, TEXT, TOKENS, TYPE_SCALE, VRM_RUNTIME, WOFF2, http,
};
use crate::machine::MachineError;
use crate::surface::Stale;
use http::{Head, ReadError};

pub(super) async fn serve(mut stream: TcpStream, shared: &Shared) {
    let _ = stream.set_nodelay(true);
    match http::read_head(&mut stream).await {
        Ok(head) if head.path == "/v1/voice" && shared.authorized(&head) => {
            super::voice::upgrade(stream, shared, head).await;
        }
        Ok(head) => {
            if route(&mut stream, shared, head).await == Done::Respond {
                linger(&mut stream).await;
            }
        }
        Err(ReadError::Gone) => {}
        Err(ReadError::Bad) => {
            http::status(&mut stream, 400).await;
            linger(&mut stream).await;
        }
        Err(ReadError::TooLarge) => {
            http::status(&mut stream, 413).await;
            linger(&mut stream).await;
        }
    }
}

/// How a route left the connection.
#[derive(PartialEq, Eq)]
enum Done {
    /// A response was written; drain and close.
    Respond,
    /// A stream ended, or the client is gone: just close.
    Close,
}

/// The page's commands to the worker: `POST` only, each an [`AvatarRequest`].
const COMMANDS: &[&str] = &[
    "/v1/wake",
    "/v1/speaking",
    "/v1/ended",
    "/v1/call",
    "/v1/call-text",
    "/v1/call-up",
    "/v1/dismissed",
    "/v1/say",
    "/v1/mic",
    "/v1/stop",
    "/v1/hotkey",
];

fn asset(path: &str) -> Option<(&'static [u8], &'static str)> {
    match path {
        "/" | "/index.html" => Some((PAGE, HTML)),
        "/avatar.js" => Some((SCRIPT, JAVASCRIPT)),
        "/call-button.js" => Some((CALL_BUTTON, JAVASCRIPT)),
        "/captions.js" => Some((CAPTIONS, JAVASCRIPT)),
        "/inputline.js" => Some((INPUT_LINE, JAVASCRIPT)),
        "/perfpanel.js" => Some((PERF_PANEL, JAVASCRIPT)),
        "/avatar.css" => Some((STYLE, CSS)),
        "/subtitles.css" => Some((SUBTITLES, CSS)),
        "/vrm.js" => Some((VRM_RUNTIME, JAVASCRIPT)),
        "/outline.js" => Some((OUTLINE, JAVASCRIPT)),
        "/characters.js" => Some((CHARACTERS, JAVASCRIPT)),
        "/a2ui.js" => Some((A2UI_SCRIPT, JAVASCRIPT)),
        "/a2ui.css" => Some((A2UI_STYLE, CSS)),
        "/tokens.css" => Some((TOKENS, CSS)),
        "/type.css" => Some((TYPE_SCALE, CSS)),
        "/error-card.css" => Some((ERROR_CARD, CSS)),
        "/errors.js" => Some((ERRORS, JAVASCRIPT)),
        "/manrope.woff2" => Some((FONT, WOFF2)),
        "/favicon.ico" => Some((ICON, ICO)),
        _ => None,
    }
}

async fn route(stream: &mut TcpStream, shared: &Shared, mut head: Head) -> Done {
    if !shared.authorized(&head) {
        // The browser's own favicon probe carries no token: a quiet 404 rather
        // than a 403. The page links the icon with its token.
        let status = if head.path == "/favicon.ico" { 404 } else { 403 };
        http::status(stream, status).await;
        return Done::Respond;
    }
    let get = matches!(head.method.as_str(), "GET" | "HEAD");
    let head_only = head.method == "HEAD";
    let post = head.method == "POST";
    if let Some((body, kind)) = asset(&head.path) {
        return serve_asset(stream, &head.method, body, kind).await;
    }
    let path = head.path.clone();
    match path.as_str() {
        "/v1/model.vrm" | "/v1/events" | "/v1/surface/events" if !get => http::status(stream, 405).await,
        "/v1/model.vrm" => match &shared.model {
            Some(model) => send_file(stream, model, GLTF_BINARY, head_only).await,
            None => http::status(stream, 404).await,
        },
        "/v1/events" => return events(stream, shared, head_only).await,
        "/v1/surface/events" => return latest_events(stream, shared, head_only, shared.surfaces.watch()).await,
        "/v1/usage/events" if !post => http::status(stream, 405).await,
        "/v1/usage/events" => {
            let _ = shared.usage.refresh().await;
            return latest_events(stream, shared, false, shared.usage.watch()).await;
        }
        "/v1/surface/action" | "/v1/surface/hide" if !post => http::status(stream, 405).await,
        "/v1/surface/action" | "/v1/surface/hide" => return surface_post(stream, shared, &mut head).await,
        "/v1/readings" if !post => http::status(stream, 405).await,
        "/v1/readings" => return commands::readings_post(stream, &mut head).await,
        "/v1/tray" if !get && !post => http::status(stream, 405).await,
        "/v1/tray" => return commands::tray(stream, shared, &mut head, post).await,
        // Even a bodyless read would count a menu opening or spend a single-use cursor.
        "/v1/tasks" if head.method != "GET" => http::status(stream, 405).await,
        "/v1/tasks" => return commands::tasks(stream, shared, &head).await,
        _ if COMMANDS.contains(&path.as_str()) && !post => http::status(stream, 405).await,
        _ if COMMANDS.contains(&path.as_str()) => return commands::command(stream, shared, &mut head).await,
        _ => return resource(stream, shared, head, &path).await,
    }
    Done::Respond
}

async fn resource(stream: &mut TcpStream, shared: &Shared, mut head: Head, path: &str) -> Done {
    let get = matches!(head.method.as_str(), "GET" | "HEAD");
    let head_only = head.method == "HEAD";
    if let Some(look) = path.strip_prefix("/v1/look/") {
        if head.method != "POST" {
            http::status(stream, 405).await;
            return Done::Respond;
        }
        return picture(stream, shared, look, &mut head).await;
    }
    if let Some(file) = path.strip_prefix("/v1/character/") {
        if get {
            character_file(stream, shared, file, head_only).await;
        } else {
            http::status(stream, 405).await;
        }
        return Done::Respond;
    }
    match path.strip_prefix("/v1/emotes/") {
        Some(name) if get => emote(stream, shared, name, head_only).await,
        Some(_) => http::status(stream, 405).await,
        None => http::status(stream, 404).await,
    }
    Done::Respond
}

async fn serve_asset(stream: &mut TcpStream, method: &str, body: &[u8], kind: &str) -> Done {
    match method {
        "GET" | "HEAD" => http::respond(stream, 200, Some(kind), body, method == "HEAD").await,
        _ => http::status(stream, 405).await,
    }
    Done::Respond
}

/// Serves `/v1/emotes/<name>`: a gesture's definition (what the page's VRM
/// runtime asks for: a bare name), else a plain file name inside the emotes
/// directory.
async fn emote(stream: &mut TcpStream, shared: &Shared, raw: &str, head_only: bool) {
    if let Some(gesture) = http::percent_decode(raw).and_then(|name| crate::gestures::find(shared.emotes.as_deref(), &name)) {
        http::respond(stream, 200, Some(JSON), gesture.definition.as_bytes(), head_only).await;
        return;
    }
    let (Some(dir), Some(name)) = (&shared.emotes, emote_name(raw)) else {
        http::status(stream, 404).await;
        return;
    };
    let kind = match Path::new(&name).extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref() {
        Some("vrma" | "glb") => GLTF_BINARY,
        Some("json") => JSON,
        _ => "application/octet-stream",
    };
    send_file(stream, &dir.join(name), kind, head_only).await;
}

/// Serves `/v1/character/<path>`: the pack's manifest or one of the assets
/// it lists; anything else is a 404.
async fn character_file(stream: &mut TcpStream, shared: &Shared, raw: &str, head_only: bool) {
    let Some(pack) = &shared.character else {
        http::status(stream, 404).await;
        return;
    };
    let Some(file) =
        http::percent_decode(raw).filter(|f| (f == crate::character::MANIFEST || crate::character::plain_path(f)) && pack.has(f))
    else {
        http::status(stream, 404).await;
        return;
    };
    let kind = match Path::new(&file).extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref() {
        Some("js") => JAVASCRIPT,
        Some("json") => JSON,
        Some("png") => PNG,
        Some("webp") => "image/webp",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("css") => CSS,
        Some("glb" | "vrm" | "vrma") => GLTF_BINARY,
        _ => "application/octet-stream",
    };
    send_file(stream, &pack.dir.join(&file), kind, head_only).await;
}

/// The decoded emote name, when it is a plain file name: letters, digits,
/// `-`, `_`, `.` and spaces, not starting with a dot, no `..`.
fn emote_name(raw: &str) -> Option<String> {
    let name = http::percent_decode(raw)?;
    let plain = !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('.')
        && !name.contains("..")
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ' '));
    plain.then_some(name)
}

/// Sends a file from disk; a missing file (or a directory) is a 404.
async fn send_file(stream: &mut TcpStream, path: &Path, kind: &str, head_only: bool) {
    let opened = async {
        let file = tokio::fs::File::open(path).await?;
        let meta = file.metadata().await?;
        Ok::<_, std::io::Error>((file, meta))
    };
    let (file, meta) = match opened.await {
        Ok((file, meta)) if meta.is_file() => (file, meta),
        _ => {
            http::status(stream, 404).await;
            return;
        }
    };
    let len = meta.len();
    let send = async {
        stream.write_all(&http::head_bytes(200, Some(kind), len)).await?;
        if !head_only {
            tokio::io::copy(&mut file.take(len), stream).await?;
        }
        stream.flush().await
    };
    let _ = timeout(FILE_TIMEOUT, send).await;
}

/// `GET /v1/events`: the latest frame, then every published frame, as SSE.
async fn events(stream: &mut TcpStream, shared: &Shared, head_only: bool) -> Done {
    let sse = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n";
    if head_only {
        let _ = timeout(http::WRITE_TIMEOUT, stream.write_all(sse.as_bytes())).await;
        return Done::Respond;
    }
    let (mut frames, first) = shared.subscribe();
    let mut looks = shared.looks.subscribe();
    let mut gestures = shared.gestures.subscribe();
    let mut out = sse.as_bytes().to_vec();
    out.extend_from_slice(&data(&first));
    let mut keepalive = interval_at(Instant::now() + KEEPALIVE, KEEPALIVE);
    let (mut reader, mut writer) = stream.split();
    let mut sink = [0u8; 512];
    loop {
        if !out.is_empty() {
            let write = async {
                writer.write_all(&out).await?;
                writer.flush().await
            };
            if !matches!(timeout(http::WRITE_TIMEOUT, write).await, Ok(Ok(()))) {
                break;
            }
        }
        out = tokio::select! {
            () = shared.stopped() => break,
            read = reader.read(&mut sink) => match read {
                // The client closed (or sent junk we ignore).
                Ok(0) | Err(_) => break,
                Ok(_) => Vec::new(),
            },
            _ = keepalive.tick() => b": ka\n\n".to_vec(),
            frame = frames.recv() => match frame {
                Ok(frame) => data(&frame),
                // Fell behind: skip to the latest rather than replay old states.
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    let (fresh, latest) = shared.subscribe();
                    frames = fresh;
                    data(&latest)
                }
                Err(broadcast::error::RecvError::Closed) => break,
            },
            look = looks.recv() => match look {
                Ok(id) => format!("event: look\ndata: {{\"id\":{id}}}\n\n").into_bytes(),
                // A missed request times out on the worker's side.
                Err(broadcast::error::RecvError::Lagged(_)) => Vec::new(),
                Err(broadcast::error::RecvError::Closed) => break,
            },
            gesture = gestures.recv() => match gesture {
                Ok(json) => format!("event: gesture
data: {json}

").into_bytes(),
                // Old gestures are not worth replaying.
                Err(broadcast::error::RecvError::Lagged(_)) => Vec::new(),
                Err(broadcast::error::RecvError::Closed) => break,
            },
        };
    }
    Done::Close
}

/// `POST /v1/look/<id>` with a JPEG body: the page's picture for request
/// `id`. `POST /v1/look/<id>/none`: the page has no camera open. 204 when
/// a waiting request took it; 404 when no request with that id waits (only
/// the worker issues ids); 400 for a body that is not a JPEG; 413 over
/// [`MAX_PICTURE`]. The picture is never written anywhere.
async fn picture(stream: &mut TcpStream, shared: &Shared, look: &str, head: &mut Head) -> Done {
    let (id, none) = match look.strip_suffix("/none") {
        Some(id) => (id, true),
        None => (look, false),
    };
    let Ok(id) = id.parse::<u64>() else {
        http::status(stream, 404).await;
        return Done::Respond;
    };
    if head.content_length > MAX_PICTURE {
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
    let picture = if none {
        None
    } else if body.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(body)
    } else {
        http::status(stream, 400).await;
        return Done::Respond;
    };
    let status = if shared.answer(id, picture) { 204 } else { 404 };
    http::status(stream, status).await;
    Done::Respond
}

/// Surface or usage now, then after every change. Slow pages skip to the latest.
async fn latest_events(
    stream: &mut TcpStream,
    shared: &Shared,
    head_only: bool,
    mut latest: tokio::sync::watch::Receiver<serde_json::Value>,
) -> Done {
    let sse = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n";
    if head_only {
        let _ = timeout(http::WRITE_TIMEOUT, stream.write_all(sse.as_bytes())).await;
        return Done::Respond;
    }
    let mut out = sse.as_bytes().to_vec();
    // Serialized JSON has no raw newlines: one `data:` line per snapshot.
    out.extend_from_slice(format!("data: {}\n\n", *latest.borrow_and_update()).as_bytes());
    let mut keepalive = interval_at(Instant::now() + KEEPALIVE, KEEPALIVE);
    let (mut reader, mut writer) = stream.split();
    let mut sink = [0u8; 512];
    loop {
        if !out.is_empty() {
            let write = async {
                writer.write_all(&out).await?;
                writer.flush().await
            };
            if !matches!(timeout(http::WRITE_TIMEOUT, write).await, Ok(Ok(()))) {
                break;
            }
        }
        out = tokio::select! {
            () = shared.stopped() => break,
            read = reader.read(&mut sink) => match read {
                Ok(0) | Err(_) => break,
                Ok(_) => Vec::new(),
            },
            _ = keepalive.tick() => b": ka\n\n".to_vec(),
            changed = latest.changed() => match changed {
                Ok(()) => format!("data: {}\n\n", *latest.borrow_and_update()).into_bytes(),
                Err(_) => break,
            },
        };
    }
    Done::Close
}

/// `POST /v1/surface/action` and `/v1/surface/hide`, with a JSON body
/// `{"surfaceId", "componentId"}` (hide: `surfaceId` only). The page names
/// the surface and the button; what the click does is read from the surface
/// the droid holds. 204 when taken; 409 when the page is behind the droid
/// (another surface, no such button) or, for a click, the droid is busy
/// with a turn; 503 when it is not ready or not running.
async fn surface_post(stream: &mut TcpStream, shared: &Shared, head: &mut Head) -> Done {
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
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
    let field = |key: &str| body.get(key).and_then(serde_json::Value::as_str);
    let stale = |why: Stale| match why {
        Stale::Surface => &b"the droid no longer holds this surface"[..],
        Stale::Button => &b"the surface has no such button"[..],
    };
    let (Some(surface), hide) = (field("surfaceId"), head.path == "/v1/surface/hide") else {
        http::status(stream, 400).await;
        return Done::Respond;
    };
    if hide {
        match shared.surfaces.hide(surface) {
            Ok(()) => http::status(stream, 204).await,
            Err(why) => http::respond(stream, 409, Some(TEXT), stale(why), false).await,
        }
        return Done::Respond;
    }
    let Some(component) = field("componentId") else {
        http::status(stream, 400).await;
        return Done::Respond;
    };
    let (text, external) = match shared.surfaces.scoped_action(surface, component) {
        Ok(text) => text,
        Err(why) => {
            http::respond(stream, 409, Some(TEXT), stale(why), false).await;
            return Done::Respond;
        }
    };
    let (reply, started) = oneshot::channel();
    if !shared.forward(AvatarRequest::Action { text, external, reply }).await {
        http::respond(stream, 503, Some(TEXT), b"the agent is not running", false).await;
        return Done::Respond;
    }
    match timeout(FORWARD_TIMEOUT, started).await {
        Ok(Ok(Ok(()))) => http::status(stream, 204).await,
        Ok(Ok(Err(MachineError::Busy))) => {
            http::respond(stream, 409, Some(TEXT), b"the droid is still working on the last request", false).await;
        }
        Ok(Ok(Err(_))) => http::respond(stream, 503, Some(TEXT), b"the droid is not set up yet", false).await,
        Ok(Err(_)) | Err(_) => http::respond(stream, 503, Some(TEXT), b"the agent did not answer", false).await,
    }
    Done::Respond
}

/// One SSE event carrying `frame` as JSON.
fn data(frame: &Frame) -> Vec<u8> {
    match serde_json::to_string(frame) {
        Ok(json) => format!("data: {json}\n\n").into_bytes(),
        Err(_) => Vec::new(),
    }
}

/// Closes our side, then drains what the client still sends (a body we did
/// not read) for a moment, so the close does not reset the connection
/// before the client has read the response.
async fn linger(stream: &mut TcpStream) {
    if stream.shutdown().await.is_err() {
        return;
    }
    let drain = async {
        let mut sink = [0u8; 8192];
        let mut left = 4 * http::MAX_BODY;
        while left > 0 {
            match stream.read(&mut sink).await {
                Ok(0) | Err(_) => break,
                Ok(n) => left = left.saturating_sub(n),
            }
        }
    };
    let _ = timeout(LINGER, drain).await;
}
