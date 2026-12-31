//! A minimal HTTP/1.1 reader and writer for the avatar page server.
//!
//! The server talks only to the webview on loopback, so this covers exactly
//! what that page sends: a request line, headers, and an optional
//! `Content-Length` body. Every non-streaming response closes the connection.

use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::time::timeout;

/// The most header bytes a request may carry.
pub const MAX_HEADER: usize = 16 * 1024;
/// The largest request body (SDP offers are a few KB).
pub const MAX_BODY: usize = 1024 * 1024;
/// How long a client has to send its headers, and then its body.
pub const READ_TIMEOUT: Duration = Duration::from_secs(10);
/// How long one response write may take.
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// A parsed request head, plus the body bytes that arrived with it.
#[derive(Debug)]
pub struct Head {
    pub method: String,
    pub path: String,
    pub query: String,
    pub host: Option<String>,
    pub content_length: usize,
    /// Body bytes read together with the headers.
    pub rest: Vec<u8>,
    /// Original bytes for the WebSocket handshake, on the voice route only.
    pub upgrade: Vec<u8>,
}

/// Why a request could not be read; each maps to a response (or none).
#[derive(Debug, PartialEq, Eq)]
pub enum ReadError {
    /// The client went away or timed out: answer nothing.
    Gone,
    /// 400.
    Bad,
    /// 413: headers or body over the limit.
    TooLarge,
}

/// Reads the request line and headers.
pub async fn read_head<R: AsyncRead + Unpin>(stream: &mut R) -> Result<Head, ReadError> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 4096];
    let end = loop {
        if let Some(end) = find_end(&buf) {
            break end;
        }
        if buf.len() > MAX_HEADER {
            return Err(ReadError::TooLarge);
        }
        let n = match timeout(READ_TIMEOUT, stream.read(&mut chunk)).await {
            Ok(Ok(0) | Err(_)) | Err(_) => return Err(ReadError::Gone),
            Ok(Ok(n)) => n,
        };
        buf.extend_from_slice(&chunk[..n]);
    };
    if end > MAX_HEADER {
        return Err(ReadError::TooLarge);
    }
    let rest = buf.split_off(end + 4);
    buf.truncate(end);
    let text = std::str::from_utf8(&buf).map_err(|_| ReadError::Bad)?;
    let mut head = parse_head(text, rest)?;
    if head.path == "/v1/voice" {
        buf.extend_from_slice(b"\r\n\r\n");
        buf.append(&mut head.rest);
        head.upgrade = buf;
    }
    Ok(head)
}

fn find_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn parse_head(text: &str, rest: Vec<u8>) -> Result<Head, ReadError> {
    let mut lines = text.split("\r\n");
    let line = lines.next().ok_or(ReadError::Bad)?;
    let mut parts = line.split(' ');
    let (Some(method), Some(target), Some(version), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return Err(ReadError::Bad);
    };
    if !version.starts_with("HTTP/1.") || method.is_empty() || !target.starts_with('/') {
        return Err(ReadError::Bad);
    }
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let mut host = None;
    let mut content_length = None;
    for line in lines {
        let (name, value) = line.split_once(':').ok_or(ReadError::Bad)?;
        let value = value.trim();
        if name.eq_ignore_ascii_case("host") {
            if host.replace(value.to_owned()).is_some() {
                return Err(ReadError::Bad);
            }
        } else if name.eq_ignore_ascii_case("content-length") {
            let n: usize = value.parse().map_err(|_| ReadError::Bad)?;
            if content_length.replace(n).is_some() {
                return Err(ReadError::Bad);
            }
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            // Only Content-Length bodies are supported.
            return Err(ReadError::Bad);
        }
    }
    Ok(Head {
        method: method.to_owned(),
        path: path.to_owned(),
        query: query.to_owned(),
        host,
        content_length: content_length.unwrap_or(0),
        rest,
        upgrade: Vec::new(),
    })
}

/// Reads the body announced by `head` (the caller has checked its size).
pub async fn read_body<R: AsyncRead + Unpin>(stream: &mut R, head: &mut Head) -> Result<Vec<u8>, ReadError> {
    let want = head.content_length;
    if want > MAX_BODY {
        return Err(ReadError::TooLarge);
    }
    let mut body = std::mem::take(&mut head.rest);
    if body.len() > want {
        // Pipelined bytes past the body: not supported, and not needed.
        body.truncate(want);
    }
    let fill = async {
        let mut chunk = [0u8; 8192];
        while body.len() < want {
            let n = stream.read(&mut chunk).await.map_err(|_| ReadError::Gone)?;
            if n == 0 {
                return Err(ReadError::Gone);
            }
            let take = n.min(want - body.len());
            body.extend_from_slice(&chunk[..take]);
        }
        Ok(())
    };
    timeout(READ_TIMEOUT, fill).await.map_err(|_| ReadError::Gone)??;
    Ok(body)
}

/// The value of query parameter `name`, as sent (not percent-decoded).
pub fn query_param<'a>(query: &'a str, name: &str) -> Option<&'a str> {
    query.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        (key == name).then_some(value)
    })
}

/// Percent-decodes a path segment; `None` when it is malformed or not UTF-8.
pub fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = bytes.get(i + 1..i + 3)?;
            let hex = std::str::from_utf8(hex).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Compares two byte strings in time that depends only on their lengths.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// The reason phrase for the statuses this server sends.
fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        413 => "Content Too Large",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "Unknown",
    }
}

/// The status line and headers of a response that closes the connection.
pub fn head_bytes(status: u16, content_type: Option<&str>, length: u64) -> Vec<u8> {
    let kind = content_type.map_or_else(String::new, |kind| format!("Content-Type: {kind}\r\n"));
    format!(
        "HTTP/1.1 {status} {}\r\n{kind}Content-Length: {length}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        reason(status)
    )
    .into_bytes()
}

/// Writes a whole response; `body` is left out for HEAD requests.
pub async fn respond<W: AsyncWrite + Unpin>(stream: &mut W, status: u16, content_type: Option<&str>, body: &[u8], head_only: bool) {
    let mut out = head_bytes(status, content_type, body.len() as u64);
    if !head_only {
        out.extend_from_slice(body);
    }
    let _ = timeout(WRITE_TIMEOUT, async {
        stream.write_all(&out).await?;
        stream.flush().await
    })
    .await;
}

/// An empty response with just a status.
pub async fn status<W: AsyncWrite + Unpin>(stream: &mut W, status: u16) {
    respond(stream, status, None, b"", false).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_head() {
        let head = parse_head("GET /v1/events?t=abc&x=1 HTTP/1.1\r\nHost: 127.0.0.1:9\r\nContent-Length: 3", b"ab".to_vec()).unwrap();
        assert_eq!(head.method, "GET");
        assert_eq!(head.path, "/v1/events");
        assert_eq!(query_param(&head.query, "t"), Some("abc"));
        assert_eq!(query_param(&head.query, "y"), None);
        assert_eq!(head.host.as_deref(), Some("127.0.0.1:9"));
        assert_eq!(head.content_length, 3);
    }

    #[test]
    fn rejects_bad_heads() {
        for text in [
            "GET /",
            "GET / HTTP/2",
            "GET x HTTP/1.1",
            "GET / HTTP/1.1\r\nHost: a\r\nHost: b",
            "POST / HTTP/1.1\r\nContent-Length: x",
            "POST / HTTP/1.1\r\nTransfer-Encoding: chunked",
            "GET / HTTP/1.1\r\nno colon",
        ] {
            assert_eq!(parse_head(text, Vec::new()).err(), Some(ReadError::Bad), "{text}");
        }
    }

    #[test]
    fn decodes_percent_escapes() {
        assert_eq!(percent_decode("a%20b").as_deref(), Some("a b"));
        assert_eq!(percent_decode("..%2Fx").as_deref(), Some("../x"));
        assert_eq!(percent_decode("%2"), None);
        assert_eq!(percent_decode("%zz"), None);
        assert_eq!(percent_decode("%ff"), None);
    }

    #[test]
    fn compares_in_constant_time() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"ab"));
    }
}
