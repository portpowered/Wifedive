//! The one-shot loopback listener of a browser sign-in (RFC 8252 §7.3):
//! `127.0.0.1` only, a port the system picks, one `GET /callback`, gone
//! after the deadline. It runs in the in-session process (`portos cloud
//! link`, which the tray starts), never in the daemon; the daemon keeps
//! the key, the PKCE verifier and `state`, and checks the callback.
//!
//! Anything other than `GET /callback` (a favicon, a port scanner) gets a
//! 404 and the listener keeps waiting. The browser's request is held open
//! until the caller knows how the sign-in ended, so the tab says so.

use std::io;
use std::time::Duration;

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

/// The most a request line and headers may take.
const MAX_REQUEST: usize = 16 * 1024;
/// How long one connection may take to send its request.
const READ_TIMEOUT: Duration = Duration::from_secs(10);

/// What the callback carried.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Callback {
    /// The user approved: the code to redeem.
    Code { code: String, state: String },
    /// An OAuth error instead, such as `access_denied` (Cancel on the
    /// consent page).
    Denied { error: String, description: Option<String>, state: String },
}

/// Why no callback arrived.
#[derive(Debug)]
pub enum CallbackError {
    /// The deadline passed first.
    Timeout,
    Io(io::Error),
}

/// What the browser tab shows once the sign-in has ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    SignedIn,
    Cancelled,
    Failed,
}

/// The listener, bound and waiting for its one callback.
pub struct Listener {
    pub port: u16,
    inner: TcpListener,
}

/// The callback's request, held open until [`Arrived::answer`].
pub struct Arrived {
    pub callback: Callback,
    stream: TcpStream,
}

impl Listener {
    /// Binds `127.0.0.1:0`: loopback only, never all interfaces.
    pub async fn bind() -> io::Result<Self> {
        let inner = TcpListener::bind(("127.0.0.1", 0)).await?;
        Ok(Self { port: inner.local_addr()?.port(), inner })
    }

    /// The address it listens on.
    #[cfg(test)]
    pub fn local_addr(&self) -> io::Result<std::net::SocketAddr> {
        self.inner.local_addr()
    }

    /// Waits up to `timeout` for `GET /callback` with a code or an error.
    /// Each connection is read on its own task, so an idle one (a browser's
    /// preconnect, a silent local socket) never holds up the callback; the
    /// first valid callback wins and the rest are dropped. Other requests
    /// are answered 404 (or 400 for a `/callback` with neither) and it goes
    /// on waiting.
    pub async fn wait(self, timeout: Duration) -> Result<Arrived, CallbackError> {
        let deadline = tokio::time::Instant::now() + timeout;
        let (tx, mut arrived) = tokio::sync::mpsc::channel(1);
        // Dropped with `wait`, which aborts the connections still open.
        let mut connections = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                () = tokio::time::sleep_until(deadline) => return Err(CallbackError::Timeout),
                Some(a) = arrived.recv() => return Ok(a),
                accepted = self.inner.accept() => {
                    let (stream, _) = accepted.map_err(CallbackError::Io)?;
                    connections.spawn(connection(stream, tx.clone()));
                }
                // Reap finished connections so the set does not grow.
                Some(_) = connections.join_next(), if !connections.is_empty() => {}
            }
        }
    }
}

/// One connection: a valid callback goes to `tx`, anything else is answered
/// here.
async fn connection(mut stream: TcpStream, tx: tokio::sync::mpsc::Sender<Arrived>) {
    let Ok(Ok(target)) = tokio::time::timeout(READ_TIMEOUT, read_target(&mut stream)).await else { return };
    match target.as_deref().and_then(parse_callback) {
        Some(Ok(callback)) => {
            let _ = tx.send(Arrived { callback, stream }).await;
        }
        Some(Err(())) => respond(&mut stream, "400 Bad Request", "Not a sign-in callback.").await,
        None => respond(&mut stream, "404 Not Found", "Not found.").await,
    }
}

impl Arrived {
    /// Shows `page` in the browser tab and closes the connection.
    pub async fn answer(mut self, page: Page) {
        let _ = self.stream.write_all(page_response(page).as_bytes()).await;
        let _ = self.stream.shutdown().await;
    }
}

/// The request target of a `GET`, or `None` for another method.
async fn read_target(stream: &mut TcpStream) -> io::Result<Option<String>> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = stream.read(&mut chunk).await?;
        if n == 0 || buf.len() + n > MAX_REQUEST {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let text = String::from_utf8_lossy(&buf);
    let mut words = text.lines().next().unwrap_or_default().split_whitespace();
    Ok(match (words.next(), words.next()) {
        (Some("GET"), Some(target)) => Some(target.to_owned()),
        _ => None,
    })
}

/// `None` when `target` is not `/callback`; `Err` for a `/callback` with
/// neither a code nor an error, or without `state`.
fn parse_callback(target: &str) -> Option<Result<Callback, ()>> {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if path != "/callback" {
        return None;
    }
    let mut code = None;
    let mut error = None;
    let mut description = None;
    let mut state = None;
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let v = decode(v);
        match k {
            "code" => code = Some(v),
            "error" => error = Some(v),
            "error_description" => description = Some(v),
            "state" => state = Some(v),
            _ => {}
        }
    }
    let Some(state) = state else { return Some(Err(())) };
    Some(match (code, error) {
        (_, Some(error)) if !error.is_empty() => Ok(Callback::Denied { error, description, state }),
        (Some(code), _) if !code.is_empty() => Ok(Callback::Code { code, state }),
        _ => Err(()),
    })
}

/// Percent-decoding, with `+` as a space (form encoding).
fn decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' => match bytes.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok()) {
                Some(b) => {
                    out.push(b);
                    i += 2;
                }
                None => out.push(b'%'),
            },
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

async fn respond(stream: &mut TcpStream, status: &str, text: &str) {
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
        text.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
}

/// A small page in the Port OS colours; no scripts, nothing loaded.
fn page_response(page: Page) -> String {
    let (title, text) = match page {
        Page::SignedIn => ("You're signed in to Port OS", "You can close this tab."),
        Page::Cancelled => ("Sign-in was cancelled", "Go back to Port OS to try again."),
        Page::Failed => ("Sign-in didn't finish", "Go back to Port OS to see why and try again."),
    };
    let body = format!(
        "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\">\
         <title>{title}</title><style>body{{margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;\
         background:#ffffff;color:#17191d;font:16px/1.5 Manrope,system-ui,sans-serif}}main{{text-align:center;padding:32px}}\
         .mark{{width:48px;height:48px;border-radius:12px;background:#ffda36;margin:0 auto 24px}}h1{{font-size:22px;margin:0 0 8px}}\
         p{{margin:0;color:#59616e}}</style></head><body><main><div class=\"mark\"></div><h1>{title}</h1><p>{text}</p></main></body></html>"
    );
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Security-Policy: default-src 'none'; style-src 'unsafe-inline'\r\n\
         Cache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    async fn get(port: u16, target: &str) -> String {
        let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        s.write_all(format!("GET {target} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").as_bytes()).await.unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).await.unwrap();
        out
    }

    #[tokio::test]
    async fn listener_returns_code_and_state() {
        let listener = Listener::bind().await.unwrap();
        let port = listener.port;
        let browser = tokio::spawn(async move { get(port, "/callback?code=c%2D1&state=s").await });
        let arrived = listener.wait(Duration::from_secs(30)).await.unwrap();
        assert_eq!(arrived.callback, Callback::Code { code: "c-1".into(), state: "s".into() });
        arrived.answer(Page::SignedIn).await;
        let page = browser.await.unwrap();
        assert!(page.starts_with("HTTP/1.1 200") && page.contains("You're signed in to Port OS"), "{page}");
        assert!(page.contains("You can close this tab."));
    }

    /// Review focus 3: something other than the browser first.
    #[tokio::test]
    async fn listener_404s_other_paths_and_keeps_waiting() {
        let listener = Listener::bind().await.unwrap();
        let port = listener.port;
        let browser = tokio::spawn(async move {
            let favicon = get(port, "/favicon.ico").await;
            let empty = get(port, "/callback").await;
            // Not a GET: a scanner's POST.
            let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            s.write_all(b"POST /callback?code=x&state=s HTTP/1.1\r\nContent-Length: 0\r\n\r\n").await.unwrap();
            let mut post = String::new();
            s.read_to_string(&mut post).await.unwrap();
            // A connection that sends nothing and goes away.
            drop(TcpStream::connect(("127.0.0.1", port)).await.unwrap());
            let page = get(port, "/callback?code=c&state=s").await;
            (favicon, empty, post, page)
        });
        let arrived = listener.wait(Duration::from_secs(30)).await.unwrap();
        assert_eq!(arrived.callback, Callback::Code { code: "c".into(), state: "s".into() });
        arrived.answer(Page::SignedIn).await;
        let (favicon, empty, post, page) = browser.await.unwrap();
        assert!(favicon.starts_with("HTTP/1.1 404"), "{favicon}");
        assert!(empty.starts_with("HTTP/1.1 400"), "{empty}");
        assert!(post.starts_with("HTTP/1.1 404"), "{post}");
        assert!(page.starts_with("HTTP/1.1 200"), "{page}");
    }

    /// An idle connection (a browser's preconnect, a silent local socket)
    /// open first does not hold up the callback behind it.
    #[tokio::test]
    async fn listener_is_not_held_up_by_a_silent_connection() {
        let listener = Listener::bind().await.unwrap();
        let port = listener.port;
        let silent = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let browser = tokio::spawn(async move { get(port, "/callback?code=c&state=s").await });
        // Well under the 10 s a connection may take to send its request.
        let arrived = tokio::time::timeout(Duration::from_secs(5), listener.wait(Duration::from_secs(30)))
            .await
            .expect("the callback waited for the silent connection")
            .unwrap();
        assert_eq!(arrived.callback, Callback::Code { code: "c".into(), state: "s".into() });
        arrived.answer(Page::SignedIn).await;
        assert!(browser.await.unwrap().starts_with("HTTP/1.1 200"));
        drop(silent);
    }

    #[tokio::test]
    async fn listener_reports_denied() {
        let listener = Listener::bind().await.unwrap();
        let port = listener.port;
        let browser = tokio::spawn(async move { get(port, "/callback?error=access_denied&error_description=User+said+no&state=s").await });
        let arrived = listener.wait(Duration::from_secs(30)).await.unwrap();
        assert_eq!(
            arrived.callback,
            Callback::Denied { error: "access_denied".into(), description: Some("User said no".into()), state: "s".into() }
        );
        arrived.answer(Page::Cancelled).await;
        assert!(browser.await.unwrap().contains("Sign-in was cancelled"));
    }

    /// The deadline is what is tested here, not a wait for some state.
    #[tokio::test]
    async fn listener_times_out() {
        let listener = Listener::bind().await.unwrap();
        let started = std::time::Instant::now();
        assert!(matches!(listener.wait(Duration::from_millis(200)).await, Err(CallbackError::Timeout)));
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[tokio::test]
    async fn listener_binds_loopback_only() {
        let listener = Listener::bind().await.unwrap();
        let addr = listener.local_addr().unwrap();
        assert_eq!(addr.ip(), std::net::IpAddr::from([127, 0, 0, 1]));
        assert_ne!(addr.port(), 0);
        assert_eq!(addr.port(), listener.port);
    }

    #[test]
    fn decode_handles_escapes_and_bad_ones() {
        assert_eq!(decode("a%2Fb+c"), "a/b c");
        assert_eq!(decode("100%"), "100%");
        assert_eq!(decode("%zz"), "%zz");
    }
}
