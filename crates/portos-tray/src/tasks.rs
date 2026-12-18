//! The Tasks and notes window's data: the droid's saved tasks, read through its authenticated
//! loopback `GET /v1/tasks`. The tray holds the private address and token; the page only sees the
//! merged list this returns. Only the first read (no cursor) records the menu opening, as the
//! droid's old in-window panel did.

use std::fmt::Write as _;
use std::time::Duration;

use portos_config::Home;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio::time::timeout;

/// A page of tasks is small; refuse anything bigger, and stop a runaway cursor.
const MAX_BODY: u64 = 16 << 20;
const MAX_PAGES: usize = 1000;
const WAIT: Duration = Duration::from_secs(15);
const STATES: [&str; 3] = ["active", "queued", "done"];

/// The droid's numeric loopback port and page token, from the file it writes.
pub async fn endpoint(home: &Home) -> Option<(u16, String)> {
    let url = tokio::fs::read_to_string(home.instance_data_dir("agent").join("avatar-url")).await.ok()?;
    let (port, query) = url.trim().strip_prefix("http://127.0.0.1:")?.split_once("/?t=")?;
    if query.len() != 32 || !query.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some((port.parse().ok()?, query.to_owned()))
}

/// The state for the page's `window.portosTasks(state)`: `{"tasks": [...]}` with each task's
/// `state`, `title` and `notes` (`{title, body}`, or `{available: false}`), or `{"error": ...}`
/// with `unreadable` (the saved snapshot cannot be read) or `failed`.
pub async fn read(home: &Home) -> Value {
    let Some((port, token)) = endpoint(home).await else { return json!({"error": "failed"}) };
    let mut pages = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..MAX_PAGES {
        match timeout(WAIT, get(port, &token, cursor.as_deref())).await {
            Ok(Ok(page)) => {
                cursor = page["cursor"].as_str().map(str::to_owned);
                pages.push(page);
                if cursor.is_none() {
                    return json!({"tasks": merge(&pages)});
                }
            }
            Ok(Err(Failure::Unreadable)) => return json!({"error": "unreadable"}),
            _ => break,
        }
    }
    json!({"error": "failed"})
}

enum Failure {
    Unreadable,
    Other,
}

fn encode(cursor: &str) -> String {
    let mut out = String::new();
    for b in cursor.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

async fn get(port: u16, token: &str, cursor: Option<&str>) -> Result<Value, Failure> {
    let mut stream = TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port)).await.map_err(|_| Failure::Other)?;
    let more = cursor.map_or_else(String::new, |c| format!("&cursor={}", encode(c)));
    let request = format!("GET /v1/tasks?t={token}{more} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.map_err(|_| Failure::Other)?;
    let mut raw = Vec::new();
    stream.take(MAX_BODY).read_to_end(&mut raw).await.map_err(|_| Failure::Other)?;
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").ok_or(Failure::Other)?;
    let head = String::from_utf8_lossy(&raw[..split]);
    let status = head.split_whitespace().nth(1).and_then(|s| s.parse::<u16>().ok()).ok_or(Failure::Other)?;
    let body: Value = serde_json::from_slice(&raw[split + 4..]).map_err(|_| Failure::Other)?;
    if status == 200 && body["tasks"].is_array() {
        return Ok(body);
    }
    if body["error"]["data"]["reason"] == "SKYDIVE_STORE_UNREADABLE" {
        return Err(Failure::Unreadable);
    }
    Err(Failure::Other)
}

/// Joins the pages into the tasks, in order. Only the first task or note on a page can continue
/// the previous page's last one (`"continued": true`). Tasks in no known state are dropped.
#[must_use]
pub fn merge(pages: &[Value]) -> Vec<Value> {
    let mut tasks: Vec<Value> = Vec::new();
    for part in pages.iter().filter_map(|p| p["tasks"].as_array()).flatten() {
        let Some(last) = tasks.last_mut().filter(|_| part["continued"] == true) else {
            tasks.push(part.clone());
            continue;
        };
        append(&mut last["title"], &part["title"]);
        for note in part["notes"].as_array().into_iter().flatten() {
            let notes = last["notes"].as_array_mut();
            match notes {
                Some(notes) if note["continued"] == true && !notes.is_empty() => {
                    let end = notes.len() - 1;
                    append(&mut notes[end]["title"], &note["title"]);
                    append(&mut notes[end]["body"], &note["body"]);
                }
                Some(notes) => notes.push(note.clone()),
                None => last["notes"] = json!([note]),
            }
        }
    }
    tasks.retain(|t| t["state"].as_str().is_some_and(|s| STATES.contains(&s)));
    tasks
        .into_iter()
        .map(|t| {
            let notes: Vec<Value> = t["notes"]
                .as_array()
                .into_iter()
                .flatten()
                .map(
                    |n| if n["available"] == false { json!({"available": false}) } else { json!({"title": n["title"], "body": n["body"]}) },
                )
                .collect();
            json!({"state": t["state"], "title": t["title"], "notes": notes})
        })
        .collect()
}

fn append(into: &mut Value, more: &Value) {
    let text = format!("{}{}", into.as_str().unwrap_or(""), more.as_str().unwrap_or(""));
    *into = Value::String(text);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_join_where_a_task_and_its_note_continue() {
        let pages = [
            json!({"tasks": [{"state":"active","title":"Play a chord","notes":[{"title":"Cho","body":"C\n"}]}], "cursor": "x"}),
            json!({"tasks": [
                {"continued":true,"state":"active","title":"","notes":[{"continued":true,"title":"rd","body":"E\nG"},{"available":false}]},
                {"state":"queued","title":"Next","notes":[]},
                {"state":"gone","title":"Hidden","notes":[]}
            ]}),
        ];
        assert_eq!(
            merge(&pages),
            [
                json!({"state":"active","title":"Play a chord","notes":[{"title":"Chord","body":"C\nE\nG"},{"available":false}]}),
                json!({"state":"queued","title":"Next","notes":[]}),
            ]
        );
    }

    #[test]
    fn cursors_are_percent_encoded() {
        assert_eq!(encode("a b/c=d~"), "a%20b%2Fc%3Dd~");
    }
}
