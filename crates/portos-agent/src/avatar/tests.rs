//! The avatar page server over raw TCP, as the webview would talk to it.

use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::time::timeout;

use super::*;

const WAIT: Duration = Duration::from_secs(10);

struct Reply {
    status: u16,
    head: String,
    body: Vec<u8>,
}

impl Reply {
    fn header(&self, name: &str) -> Option<&str> {
        self.head.split("\r\n").skip(1).find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case(name).then(|| value.trim())
        })
    }
}

async fn plain_server() -> (AvatarServer, mpsc::Receiver<AvatarRequest>) {
    with_files(None, None).await
}

async fn with_files(model: Option<PathBuf>, emotes: Option<PathBuf>) -> (AvatarServer, mpsc::Receiver<AvatarRequest>) {
    let (tx, rx) = mpsc::channel(8);
    let server = AvatarServer::start(0, model, emotes, None, tx).await.unwrap();
    (server, rx)
}

fn host(server: &AvatarServer) -> String {
    format!("127.0.0.1:{}", server.port())
}

/// Sends `raw` and reads the whole response (the server closes after it).
async fn exchange(server: &AvatarServer, raw: &[u8]) -> Reply {
    let mut stream = TcpStream::connect(("127.0.0.1", server.port())).await.unwrap();
    stream.write_all(raw).await.unwrap();
    let mut out = Vec::new();
    timeout(WAIT, stream.read_to_end(&mut out)).await.unwrap().unwrap();
    let end = out.windows(4).position(|w| w == b"\r\n\r\n").expect("a response head");
    let head = String::from_utf8(out[..end].to_vec()).unwrap();
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    Reply { status, head, body: out[end + 4..].to_vec() }
}

async fn get(server: &AvatarServer, target: &str) -> Reply {
    request(server, "GET", target, b"").await
}

/// A request to `path` with the server's token and Host.
async fn request(server: &AvatarServer, method: &str, path: &str, body: &[u8]) -> Reply {
    let sep = if path.contains('?') { '&' } else { '?' };
    let mut raw =
        format!("{method} {path}{sep}t={} HTTP/1.1\r\nHost: {}\r\nContent-Length: {}\r\n\r\n", server.token(), host(server), body.len())
            .into_bytes();
    raw.extend_from_slice(body);
    exchange(server, &raw).await
}

async fn next_request(rx: &mut mpsc::Receiver<AvatarRequest>) -> AvatarRequest {
    timeout(WAIT, rx.recv()).await.unwrap().unwrap()
}

#[tokio::test]
async fn serves_page_with_token() {
    let (server, _rx) = plain_server().await;
    assert_eq!(server.token().len(), 32);
    assert!(server.token().chars().all(|c| c.is_ascii_hexdigit()));
    assert_eq!(server.url(), format!("http://127.0.0.1:{}/?t={}", server.port(), server.token()));

    for (path, kind, body) in [
        ("/", "text/html; charset=utf-8", PAGE),
        ("/avatar.js", "text/javascript; charset=utf-8", SCRIPT),
        ("/captions.js", "text/javascript; charset=utf-8", CAPTIONS),
        ("/avatar.css", "text/css; charset=utf-8", STYLE),
        ("/subtitles.css", "text/css; charset=utf-8", SUBTITLES),
        ("/vrm.js", "text/javascript; charset=utf-8", VRM_RUNTIME),
        ("/outline.js", "text/javascript; charset=utf-8", OUTLINE),
        ("/characters.js", "text/javascript; charset=utf-8", CHARACTERS),
        ("/a2ui.js", "text/javascript; charset=utf-8", A2UI_SCRIPT),
        ("/a2ui.css", "text/css; charset=utf-8", A2UI_STYLE),
        ("/tokens.css", "text/css; charset=utf-8", TOKENS),
        ("/type.css", "text/css; charset=utf-8", TYPE_SCALE),
        ("/error-card.css", "text/css; charset=utf-8", ERROR_CARD),
        ("/errors.js", "text/javascript; charset=utf-8", ERRORS),
        ("/manrope.woff2", "font/woff2", FONT),
        ("/favicon.ico", "image/x-icon", ICON),
    ] {
        let reply = get(&server, path).await;
        assert_eq!(reply.status, 200, "{path}");
        assert_eq!(reply.header("content-type"), Some(kind), "{path}");
        assert_eq!(reply.header("cache-control"), Some("no-store"), "{path}");
        assert_eq!(reply.header("content-security-policy"), None, "{path}");
        assert_eq!(reply.body, body, "{path}");
    }
    // localhost is a valid Host too.
    let raw = format!("GET /?t={} HTTP/1.1\r\nHost: localhost:{}\r\n\r\n", server.token(), server.port());
    assert_eq!(exchange(&server, raw.as_bytes()).await.status, 200);
    assert_eq!(get(&server, "/nope").await.status, 404);
}

#[tokio::test]
async fn requests_without_token_are_forbidden() {
    let (server, _rx) = plain_server().await;
    let port = server.port();
    let token = server.token().to_owned();
    let wrong = "0".repeat(32);
    for raw in [
        format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
        format!("GET /?t= HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
        format!("GET /?t={wrong} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
        format!("GET /?t={token}0 HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
        format!("GET /?t={token} HTTP/1.1\r\nHost: evil.example:{port}\r\n\r\n"),
        format!("GET /?t={token} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n"),
        format!("GET /?t={token} HTTP/1.1\r\nHost: 127.0.0.1:1{port}\r\n\r\n"),
        format!("GET /?t={token} HTTP/1.1\r\n\r\n"),
        format!("GET /nope HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
        format!("POST /v1/wake HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: 0\r\n\r\n"),
    ] {
        let reply = exchange(&server, raw.as_bytes()).await;
        assert_eq!(reply.status, 403, "{raw}");
        assert_eq!(reply.body, b"", "{raw}");
        assert_eq!(reply.header("content-type"), None, "{raw}");
    }
}

#[tokio::test]
async fn favicon_needs_the_token() {
    let (server, _rx) = plain_server().await;
    // The browser's own probe has no token: a quiet 404, not the icon.
    let raw = format!("GET /favicon.ico HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n", server.port());
    let reply = exchange(&server, raw.as_bytes()).await;
    assert_eq!(reply.status, 404);
    assert_eq!(reply.body, b"");
    let reply = get(&server, "/favicon.ico").await;
    assert_eq!(reply.status, 200);
    assert_eq!(reply.body, ICON);
}

#[test]
fn page_links_the_brand_assets_with_its_token() {
    let page = std::str::from_utf8(PAGE).unwrap();
    for path in [
        "/tokens.css",
        "/type.css",
        "/error-card.css",
        "/errors.js",
        "/manrope.woff2",
        "/favicon.ico",
        "/avatar.css",
        "/avatar.js",
        "/a2ui.css",
        "/a2ui.js",
    ] {
        assert!(page.contains(&format!("\"{path}\" + q")), "{path}");
    }
    // The real Port OS tokens and font, not stand-ins.
    let tokens = std::str::from_utf8(TOKENS).unwrap();
    assert!(tokens.contains("--portos-brand-gold: #ffda36;"));
    assert!(tokens.contains("prefers-color-scheme: dark"));
    // The desktop's type scale, built on them.
    let scale = std::str::from_utf8(TYPE_SCALE).unwrap();
    for level in ["display", "title", "heading", "body", "label", "caption"] {
        assert!(scale.contains(&format!("--type-{level}-size:")), "{level}");
    }
    assert_eq!(&FONT[..4], b"wOF2");
    assert_eq!(ICON[..4], [0, 0, 1, 0]);
}

#[tokio::test]
async fn missing_model_is_404() {
    let (server, _rx) = plain_server().await;
    assert_eq!(get(&server, "/v1/model.vrm").await.status, 404);
    assert_eq!(request(&server, "HEAD", "/v1/model.vrm", b"").await.status, 404);

    let dir = tempfile::tempdir().unwrap();
    let (server, _rx) = with_files(Some(dir.path().join("missing.vrm")), None).await;
    assert_eq!(get(&server, "/v1/model.vrm").await.status, 404);
    // A directory is not a model either.
    let (server, _rx) = with_files(Some(dir.path().to_owned()), None).await;
    assert_eq!(get(&server, "/v1/model.vrm").await.status, 404);
}

#[tokio::test]
async fn model_is_served() {
    let dir = tempfile::tempdir().unwrap();
    let model = dir.path().join("droid.vrm");
    let bytes: Vec<u8> = b"glTF".iter().copied().chain((0..100_000u32).map(|i| (i % 251) as u8)).collect();
    std::fs::write(&model, &bytes).unwrap();
    let (server, _rx) = with_files(Some(model), None).await;

    let reply = get(&server, "/v1/model.vrm").await;
    assert_eq!(reply.status, 200);
    assert_eq!(reply.header("content-type"), Some("model/gltf-binary"));
    assert_eq!(reply.header("content-length"), Some(bytes.len().to_string().as_str()));
    assert_eq!(reply.body, bytes);
}

#[tokio::test]
async fn head_has_no_body() {
    let dir = tempfile::tempdir().unwrap();
    let model = dir.path().join("droid.vrm");
    std::fs::write(&model, b"glTF model").unwrap();
    let (server, _rx) = with_files(Some(model), None).await;

    for (path, len) in [("/", PAGE.len()), ("/vrm.js", VRM_RUNTIME.len()), ("/v1/model.vrm", 10)] {
        let reply = request(&server, "HEAD", path, b"").await;
        assert_eq!(reply.status, 200, "{path}");
        assert_eq!(reply.header("content-length"), Some(len.to_string().as_str()), "{path}");
        assert_eq!(reply.body, b"", "{path}");
    }
    let reply = request(&server, "HEAD", "/v1/events", b"").await;
    assert_eq!(reply.status, 200);
    assert_eq!(reply.header("content-type"), Some("text/event-stream"));
    assert_eq!(reply.body, b"");
}

/// An open `/v1/events` stream.
struct Events {
    stream: TcpStream,
    buf: Vec<u8>,
}

impl Events {
    async fn open(server: &AvatarServer) -> Events {
        Events::at(server, "/v1/events").await
    }

    async fn at(server: &AvatarServer, path: &str) -> Events {
        let mut stream = TcpStream::connect(("127.0.0.1", server.port())).await.unwrap();
        let raw = format!("GET {path}?t={} HTTP/1.1\r\nHost: {}\r\n\r\n", server.token(), host(server));
        stream.write_all(raw.as_bytes()).await.unwrap();
        let mut events = Events { stream, buf: Vec::new() };
        let head = events.until(b"\r\n\r\n").await;
        let head = String::from_utf8(head).unwrap();
        assert!(head.starts_with("HTTP/1.1 200 "), "{head}");
        assert!(head.to_ascii_lowercase().contains("content-type: text/event-stream"), "{head}");
        events
    }

    /// The bytes up to and including `end`.
    async fn until(&mut self, end: &[u8]) -> Vec<u8> {
        let read = async {
            loop {
                if let Some(at) = self.buf.windows(end.len()).position(|w| w == end) {
                    return self.buf.drain(..at + end.len()).collect::<Vec<u8>>();
                }
                let mut chunk = [0u8; 4096];
                let n = self.stream.read(&mut chunk).await.unwrap();
                assert!(n > 0, "the stream ended");
                self.buf.extend_from_slice(&chunk[..n]);
            }
        };
        timeout(WAIT, read).await.unwrap()
    }

    /// The next `data:` event, parsed.
    async fn frame(&mut self) -> serde_json::Value {
        loop {
            let event = String::from_utf8(self.until(b"\n\n").await).unwrap();
            if let Some(json) = event.strip_prefix("data: ") {
                return serde_json::from_str(json.trim_end()).unwrap();
            }
        }
    }
}

#[tokio::test]
async fn events_stream_latest_frame() {
    let (server, _rx) = plain_server().await;
    server.publish(Frame { state: "thinking".into(), ..Frame::default() });
    server.publish(Frame {
        state: "setup".into(),
        caption: Some("Sign in\nplease".into()),
        reason: None,
        caption_spoken: false,
        login: Some(crate::codex::Login { url: "https://example.test/device".into(), code: "AB-12".into() }),
        voice: false,
        camera: false,
        camera_stills: false,
        wake_word: false,
        sounds: true,
        starting: true,
        session: None,
        say: None,
        call_text: None,
        wake: None,
        show: None,
    });
    let mut events = Events::open(&server).await;
    let first = events.frame().await;
    assert_eq!(first["state"], "setup");
    assert_eq!(first["caption"], "Sign in\nplease");
    assert_eq!(first["caption_spoken"], false);
    assert_eq!(first["login"]["code"], "AB-12");
    assert_eq!(first["sounds"], true);
    assert_eq!(first["starting"], true);

    server.publish(Frame { state: "listening".into(), voice: true, camera: true, session: Some("s1".into()), ..Frame::default() });
    let next = events.frame().await;
    assert_eq!(next["state"], "listening");
    assert_eq!(next["voice"], true);
    assert_eq!(next["camera"], true);
    assert_eq!(next["session"], "s1");

    // A second stream starts with the latest.
    let mut other = Events::open(&server).await;
    assert_eq!(other.frame().await["state"], "listening");

    // Stopping ends the streams.
    server.stop();
    let mut rest = Vec::new();
    timeout(WAIT, events.stream.read_to_end(&mut rest)).await.unwrap().unwrap();
}

#[tokio::test]
async fn wake_speaking_ended_are_forwarded() {
    let (server, mut rx) = plain_server().await;

    let worker = tokio::spawn(async move {
        for answer in [Ok(()), Err("Codex isn't ready".to_owned())] {
            let AvatarRequest::Wake { reply } = next_request(&mut rx).await else { panic!("not a wake") };
            reply.send(answer).unwrap();
        }
        rx
    });
    assert_eq!(request(&server, "POST", "/v1/wake", b"").await.status, 204);
    let refused = request(&server, "POST", "/v1/wake", b"").await;
    assert_eq!((refused.status, refused.body.as_slice()), (409, b"Codex isn't ready".as_slice()));
    let mut rx = worker.await.unwrap();

    assert_eq!(request(&server, "POST", "/v1/speaking", b"1").await.status, 204);
    assert!(matches!(next_request(&mut rx).await, AvatarRequest::Speaking(true)));
    assert_eq!(request(&server, "POST", "/v1/speaking", b"0").await.status, 204);
    assert!(matches!(next_request(&mut rx).await, AvatarRequest::Speaking(false)));
    assert_eq!(request(&server, "POST", "/v1/speaking", b"maybe").await.status, 400);

    assert_eq!(request(&server, "POST", "/v1/ended", b"").await.status, 204);
    assert!(matches!(next_request(&mut rx).await, AvatarRequest::Ended));
    // End call: the user hung up.
    assert_eq!(request(&server, "POST", "/v1/ended", b"hang-up").await.status, 204);
    assert!(matches!(next_request(&mut rx).await, AvatarRequest::HangUp));
    assert_eq!(request(&server, "POST", "/v1/ended", b"later").await.status, 400);

    assert_eq!(get(&server, "/v1/wake").await.status, 405);
    assert!(rx.try_recv().is_err());

    // The worker gone: the page learns it.
    drop(rx);
    assert_eq!(request(&server, "POST", "/v1/wake", b"").await.status, 503);
}

#[tokio::test]
async fn call_relays_offer_and_answer() {
    let (server, mut rx) = plain_server().await;
    let worker = tokio::spawn(async move {
        for answer in [Ok("v=0 answer".to_owned()), Err("realtime refused".to_owned())] {
            let AvatarRequest::Call { sdp, reply } = next_request(&mut rx).await else { panic!("not a call") };
            assert_eq!(sdp, "v=0 offer");
            reply.send(answer).unwrap();
        }
        // A dropped reply is an error too.
        let AvatarRequest::Call { reply, .. } = next_request(&mut rx).await else { panic!("not a call") };
        drop(reply);
    });

    let reply = request(&server, "POST", "/v1/call", b"v=0 offer").await;
    assert_eq!(reply.status, 200);
    assert_eq!(reply.header("content-type"), Some("application/sdp"));
    assert_eq!(reply.body, b"v=0 answer");

    let reply = request(&server, "POST", "/v1/call", b"v=0 offer").await;
    assert_eq!(reply.status, 502);
    assert_eq!(reply.body, b"realtime refused");

    let reply = request(&server, "POST", "/v1/call", b"v=0 offer").await;
    assert_eq!(reply.status, 502);
    timeout(WAIT, worker).await.unwrap().unwrap();

    assert_eq!(request(&server, "POST", "/v1/call", b"").await.status, 400);
}

#[tokio::test]
async fn oversized_body_is_413() {
    let (server, mut rx) = plain_server().await;
    // Only the head: the server answers from Content-Length alone.
    let raw =
        format!("POST /v1/call?t={} HTTP/1.1\r\nHost: {}\r\nContent-Length: {}\r\n\r\n", server.token(), host(&server), 2 * http::MAX_BODY);
    assert_eq!(exchange(&server, raw.as_bytes()).await.status, 413);

    // Headers over the limit.
    let raw = format!("GET /?t={} HTTP/1.1\r\nHost: {}\r\nX-Pad: {}\r\n\r\n", server.token(), host(&server), "a".repeat(20_000));
    assert_eq!(exchange(&server, raw.as_bytes()).await.status, 413);

    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn emotes_are_served_without_traversal() {
    let root = tempfile::tempdir().unwrap();
    let emotes = root.path().join("emotes");
    std::fs::create_dir(&emotes).unwrap();
    std::fs::write(emotes.join("wave.vrma"), b"glTF wave").unwrap();
    std::fs::write(emotes.join("pack.json"), b"{}").unwrap();
    std::fs::write(root.path().join("x"), b"secret").unwrap();
    let (server, _rx) = with_files(None, Some(emotes)).await;

    let reply = get(&server, "/v1/emotes/wave.vrma").await;
    assert_eq!(reply.status, 200);
    assert_eq!(reply.header("content-type"), Some("model/gltf-binary"));
    assert_eq!(reply.body, b"glTF wave");
    assert_eq!(get(&server, "/v1/emotes/pack.json").await.header("content-type"), Some("application/json"));

    for path in [
        "/v1/emotes/..%2Fx",
        "/v1/emotes/../x",
        "/v1/emotes/%2E%2E%2Fx",
        "/v1/emotes/..%5Cx",
        "/v1/emotes/..",
        "/v1/emotes/",
        "/v1/emotes/missing.vrma",
        "/v1/emotes/C:%2Fx",
    ] {
        let reply = get(&server, path).await;
        assert_eq!(reply.status, 404, "{path}");
        assert_eq!(reply.body, b"", "{path}");
    }

    // No emotes directory: every emote is missing.
    let (bare, _rx) = plain_server().await;
    assert_eq!(get(&bare, "/v1/emotes/wave.vrma").await.status, 404);
}

#[tokio::test]
async fn a_character_pack_serves_its_listed_files_only() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("pack");
    std::fs::create_dir_all(dir.join("art")).unwrap();
    std::fs::write(dir.join("character.js"), b"// the pack").unwrap();
    std::fs::write(dir.join("art").join("face.png"), b"PNG data").unwrap();
    std::fs::write(dir.join("notes.txt"), b"not listed").unwrap();
    std::fs::write(root.path().join("x"), b"secret").unwrap();
    let manifest =
        crate::character::manifest_for(&dir, "Test", "character.js", &["character.js", "art/face.png"], &[("idle", "Idle")], &[]);
    std::fs::write(dir.join("character.json"), manifest.to_string()).unwrap();
    let pack = crate::character::check(&dir).unwrap();
    let (tx, _rx) = mpsc::channel(8);
    let server = AvatarServer::start(0, None, None, Some(pack), tx).await.unwrap();

    for (path, kind, body) in [
        ("/v1/character/character.json", "application/json", manifest.to_string().into_bytes()),
        ("/v1/character/character.js", "text/javascript; charset=utf-8", b"// the pack".to_vec()),
        ("/v1/character/art/face.png", "image/png", b"PNG data".to_vec()),
        ("/v1/character/art%2Fface.png", "image/png", b"PNG data".to_vec()),
    ] {
        let reply = get(&server, path).await;
        assert_eq!(reply.status, 200, "{path}");
        assert_eq!(reply.header("content-type"), Some(kind), "{path}");
        assert_eq!(reply.body, body, "{path}");
    }
    for path in [
        "/v1/character/notes.txt",
        "/v1/character/../x",
        "/v1/character/..%2Fx",
        "/v1/character/art/../character.js",
        "/v1/character/",
        "/v1/character/ART/face.png",
    ] {
        assert_eq!(get(&server, path).await.status, 404, "{path}");
    }
    assert_eq!(request(&server, "POST", "/v1/character/character.js", b"").await.status, 405);

    // No pack: the page falls back to the model or the eyes.
    let (bare, _rx) = plain_server().await;
    assert_eq!(get(&bare, "/v1/character/character.json").await.status, 404);
}

#[tokio::test]
async fn stop_closes_the_port() {
    let (server, _rx) = plain_server().await;
    let port = server.port();
    drop(server);
    // The listener closes once the accept task sees the stop.
    let closed = async {
        loop {
            match TcpStream::connect(("127.0.0.1", port)).await {
                Err(_) => return,
                Ok(stream) => drop(stream),
            }
            tokio::task::yield_now().await;
        }
    };
    timeout(WAIT, closed).await.unwrap();
}

impl Events {
    /// The next `look` event's request id.
    async fn look(&mut self) -> u64 {
        loop {
            let event = String::from_utf8(self.until(b"\n\n").await).unwrap();
            if let Some(json) = event.strip_prefix("event: look\ndata: ") {
                let v: serde_json::Value = serde_json::from_str(json.trim_end()).unwrap();
                return v["id"].as_u64().unwrap();
            }
        }
    }
}

const JPEG: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 3, 0xFF, 0xD9];

fn reason(e: &RpcError) -> Option<&str> {
    e.data.as_ref().and_then(|d| d.get("reason")).and_then(serde_json::Value::as_str)
}

#[tokio::test]
async fn camera_without_a_page_is_typed() {
    let (server, _rx) = plain_server().await;
    let e = server.camera().look(WAIT).await.unwrap_err();
    assert_eq!(e.code, error_codes::UNAVAILABLE);
    assert_eq!(e.kind(), Some("UNAVAILABLE"));
    assert_eq!(reason(&e), Some(NO_AVATAR_PAGE));
}

#[tokio::test]
async fn the_page_answers_a_look_with_its_picture() {
    let (server, _rx) = plain_server().await;
    let mut page = Events::open(&server).await;
    page.frame().await;
    let camera = server.camera();
    let look = tokio::spawn(async move { camera.look(WAIT).await });
    let id = page.look().await;
    // Only an id the worker issued, only with the token, only a JPEG, capped.
    assert_eq!(request(&server, "POST", &format!("/v1/look/{}", id + 1), JPEG).await.status, 404);
    assert_eq!(request(&server, "POST", "/v1/look/x", JPEG).await.status, 404);
    assert_eq!(request(&server, "GET", &format!("/v1/look/{id}"), b"").await.status, 405);
    assert_eq!(request(&server, "POST", &format!("/v1/look/{id}"), b"not a jpeg").await.status, 400);
    let raw = format!("POST /v1/look/{id} HTTP/1.1\r\nHost: {}\r\nContent-Length: {}\r\n\r\n", host(&server), JPEG.len());
    let mut forbidden = raw.into_bytes();
    forbidden.extend_from_slice(JPEG);
    assert_eq!(exchange(&server, &forbidden).await.status, 403);
    let raw = format!(
        "POST /v1/look/{id}?t={} HTTP/1.1\r\nHost: {}\r\nContent-Length: {}\r\n\r\n",
        server.token(),
        host(&server),
        MAX_PICTURE + 1
    );
    assert_eq!(exchange(&server, raw.as_bytes()).await.status, 413);
    assert_eq!(request(&server, "POST", &format!("/v1/look/{id}"), JPEG).await.status, 204);
    assert_eq!(look.await.unwrap().unwrap(), JPEG);
    // Answered: a second picture for it is refused.
    assert_eq!(request(&server, "POST", &format!("/v1/look/{id}"), JPEG).await.status, 404);
}

#[tokio::test]
async fn a_page_without_a_camera_says_so() {
    let (server, _rx) = plain_server().await;
    let mut first = Events::open(&server).await;
    let mut second = Events::open(&server).await;
    first.frame().await;
    second.frame().await;
    // One page has no camera, the other has: the picture wins.
    let camera = server.camera();
    let look = tokio::spawn(async move { camera.look(WAIT).await });
    let id = first.look().await;
    assert_eq!(second.look().await, id);
    assert_eq!(request(&server, "POST", &format!("/v1/look/{id}/none"), b"").await.status, 204);
    assert_eq!(request(&server, "POST", &format!("/v1/look/{id}"), JPEG).await.status, 204);
    assert_eq!(look.await.unwrap().unwrap(), JPEG);
    // Neither has one: no camera.
    let camera = server.camera();
    let look = tokio::spawn(async move { camera.look(WAIT).await });
    let id = first.look().await;
    for _ in 0..2 {
        assert_eq!(request(&server, "POST", &format!("/v1/look/{id}/none"), b"").await.status, 204);
    }
    let e = look.await.unwrap().unwrap_err();
    assert_eq!((e.code, reason(&e)), (error_codes::UNAVAILABLE, Some(NO_CAMERA)));
    drop(second);
}

#[tokio::test]
async fn a_page_that_does_not_answer_times_out() {
    let (server, _rx) = plain_server().await;
    let mut page = Events::open(&server).await;
    page.frame().await;
    let e = server.camera().look(Duration::from_millis(200)).await.unwrap_err();
    assert_eq!((e.code, reason(&e)), (error_codes::TIMEOUT, Some(CAMERA_TIMEOUT)));
    // The request is gone: a late picture is refused.
    let id = page.look().await;
    assert_eq!(request(&server, "POST", &format!("/v1/look/{id}"), JPEG).await.status, 404);
}

impl Events {
    /// The next `gesture` event.
    async fn gesture(&mut self) -> serde_json::Value {
        loop {
            let event = String::from_utf8(self.until(b"\n\n").await).unwrap();
            if let Some(json) = event.strip_prefix("event: gesture\ndata: ") {
                return serde_json::from_str(json.trim_end()).unwrap();
            }
        }
    }
}

#[tokio::test]
async fn a_gesture_goes_to_the_open_page() {
    let (server, _rx) = plain_server().await;
    let gestures = server.gestures();
    // No page: nothing can show it.
    let e = gestures.show("wave").unwrap_err();
    assert_eq!(e.code, error_codes::UNAVAILABLE);
    assert_eq!(reason(&e), Some(NO_AVATAR_PAGE));

    let mut page = Events::open(&server).await;
    page.frame().await;
    assert_eq!(gestures.show("wave").unwrap().duration_ms, 1900);
    assert_eq!(page.gesture().await, serde_json::json!({"id": 2, "name": "wave", "ms": 1900}));
    gestures.show("nod").unwrap();
    assert_eq!(page.gesture().await["name"], "nod");

    // An unknown name is the caller's mistake, and the page hears nothing.
    for name in ["moonwalk", "Wave", "../wave", ""] {
        let e = gestures.show(name).unwrap_err();
        assert_eq!(e.code, error_codes::INVALID_PARAMS, "{name}");
        assert_eq!(e.kind(), Some("INVALID_PARAMS"));
        assert_eq!(reason(&e), Some(UNKNOWN_GESTURE));
        assert!(e.message.contains("wave, nod"), "{}", e.message);
    }
    gestures.show("shake_head").unwrap();
    assert_eq!(page.gesture().await["name"], "shake_head");

    // The same gesture while it plays is not started again (the brain's
    // tool and the droid's words may both ask for it); another one is.
    assert_eq!(gestures.show("shake_head").unwrap().name, "shake_head");
    gestures.show("thumbs_up").unwrap();
    assert_eq!(page.gesture().await["name"], "thumbs_up", "the second shake_head reached the page");
}

#[tokio::test]
async fn the_page_gets_a_gestures_definition_by_its_bare_name() {
    let root = tempfile::tempdir().unwrap();
    let emotes = root.path().join("emotes");
    std::fs::create_dir(&emotes).unwrap();
    let bow = r#"{"format":1,"name":"bow","duration_ms":800,"keyframes":[{"t_ms":0},{"t_ms":800,"bones":{"spine":[20,0,0]}}]}"#;
    std::fs::write(emotes.join("bow.json"), bow).unwrap();
    let (server, _rx) = with_files(None, Some(emotes)).await;
    // What vrm.js asks for: `/v1/emotes/<name>`, no extension.
    let reply = get(&server, "/v1/emotes/wave").await;
    assert_eq!(reply.status, 200);
    assert_eq!(reply.header("content-type"), Some("application/json"));
    let wave: serde_json::Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!((wave["name"].as_str(), wave["duration_ms"].as_u64()), (Some("wave"), Some(1900)));
    assert_eq!(get(&server, "/v1/emotes/bow").await.body, bow.as_bytes());
    // The file itself is still there by its file name.
    assert_eq!(get(&server, "/v1/emotes/bow.json").await.body, bow.as_bytes());
    assert_eq!(get(&server, "/v1/emotes/moonwalk").await.status, 404);
    // The built-ins need no emotes folder.
    let (bare, _rx) = plain_server().await;
    assert_eq!(get(&bare, "/v1/emotes/nod").await.status, 200);
    assert_eq!(get(&bare, "/v1/emotes/bow").await.status, 404);
}

/// A surface with one button, as `generative-ui` `show-surface` carries it.
fn card() -> serde_json::Value {
    serde_json::json!({
        "surfaceId": "kitchen",
        "a2ui": [
            {"version": "1.0", "createSurface": {"surfaceId": "kitchen", "catalogId": crate::surface::catalog::BASIC_CATALOG}},
            {"version": "1.0", "updateComponents": {"surfaceId": "kitchen", "components": [
                {"id": "root", "component": "Card", "child": "off"},
                {"id": "off", "component": "Button", "child": "label", "action": {"event": {"name": "turn-off", "context": {"device": "kitchen"}}}},
                {"id": "label", "component": "Text", "text": "Turn off"},
            ]}},
        ],
    })
}

#[tokio::test]
async fn surface_streams_and_its_button_becomes_a_turn() {
    let (server, mut rx) = plain_server().await;
    let mut events = Events::at(&server, "/v1/surface/events").await;
    assert_eq!(events.frame().await, serde_json::Value::Null);

    server.surfaces().show(&card()).unwrap();
    let shown = events.frame().await;
    assert_eq!(shown["surfaceId"], "kitchen");
    assert_eq!(shown["visible"], true);
    assert_eq!(shown["components"].as_array().unwrap().len(), 3);

    let click = br#"{"surfaceId":"kitchen","componentId":"off"}"#;
    let (asked, answered) = tokio::join!(request(&server, "POST", "/v1/surface/action", click), async {
        let AvatarRequest::Action { text, reply } = next_request(&mut rx).await else { panic!("not an action") };
        assert!(text.starts_with("Screen action turn-off on surface kitchen."), "{text}");
        reply.send(Ok(())).unwrap();
    });
    let () = answered;
    assert_eq!(asked.status, 204);

    // Busy: 409. Not set up: 503.
    for (answer, status) in [(MachineError::Busy, 409), (MachineError::NotReady, 503)] {
        let (asked, ()) = tokio::join!(request(&server, "POST", "/v1/surface/action", click), async {
            let AvatarRequest::Action { reply, .. } = next_request(&mut rx).await else { panic!("not an action") };
            reply.send(Err(answer)).unwrap();
        });
        assert_eq!(asked.status, status);
    }

    // The page behind the droid: no turn.
    let stale = request(&server, "POST", "/v1/surface/action", br#"{"surfaceId":"kitchen","componentId":"label"}"#).await;
    assert_eq!(stale.status, 409);
    let stale = request(&server, "POST", "/v1/surface/action", br#"{"surfaceId":"other","componentId":"off"}"#).await;
    assert_eq!(stale.status, 409);
    assert_eq!(request(&server, "POST", "/v1/surface/action", b"not json").await.status, 400);
    assert_eq!(get(&server, "/v1/surface/action").await.status, 405);
    assert!(rx.try_recv().is_err());

    // Putting it away keeps the surface, hidden.
    assert_eq!(request(&server, "POST", "/v1/surface/hide", br#"{"surfaceId":"kitchen"}"#).await.status, 204);
    assert_eq!(events.frame().await["visible"], false);
    assert_eq!(request(&server, "POST", "/v1/surface/hide", br#"{"surfaceId":"other"}"#).await.status, 409);

    server.surfaces().close(&serde_json::json!({"surfaceId": "kitchen"})).unwrap();
    assert_eq!(events.frame().await, serde_json::Value::Null);

    // The worker gone: the page learns it.
    server.surfaces().show(&card()).unwrap();
    drop(rx);
    assert_eq!(request(&server, "POST", "/v1/surface/action", click).await.status, 503);
}

/// A subtitle line's readings: JSON segments, the line's text unchanged.
#[tokio::test]
async fn readings_are_segments_with_ruby() {
    let (server, mut rx) = plain_server().await;
    let reply = request(&server, "POST", "/v1/readings", "我爱Rust！".as_bytes()).await;
    assert_eq!((reply.status, reply.header("content-type")), (200, Some("application/json")));
    let line: serde_json::Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(
        line,
        serde_json::json!({"lang": "zh-Hans", "segments": [
            {"text": "我", "reading": "wǒ"}, {"text": "爱", "reading": "ài"}, {"text": "Rust！"}
        ]})
    );
    let reply = request(&server, "POST", "/v1/readings", b"Hello.").await;
    assert_eq!(serde_json::from_slice::<serde_json::Value>(&reply.body).unwrap()["segments"], serde_json::json!([{"text": "Hello."}]));
    assert_eq!(request(&server, "POST", "/v1/readings", b"\xff\xfe").await.status, 400);
    assert_eq!(request(&server, "POST", "/v1/readings", &vec![b'a'; readings::MAX_TEXT + 1]).await.status, 413);
    assert_eq!(get(&server, "/v1/readings").await.status, 405);
    // Nothing reaches the worker.
    assert!(rx.try_recv().is_err());
}
