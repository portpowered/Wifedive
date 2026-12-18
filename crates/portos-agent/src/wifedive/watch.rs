//! Follows the wifedive route: runs `portos events --type attributes --type
//! instance` and passes each change of the wifedive route's attributes on
//! to the droid. The whole update is passed on, including microphone availability and
//! the refusal counter. Where the status may have changed unseen (the watch starts,
//! it missed events: a `gap` line, or the wifedive instance changed, such
//! as stopping mid-call), it asks the droid to read the status. A watch that
//! ends (no daemon yet, the daemon restarting) is started again after 1, 2,
//! 5, then every 30 seconds, until one runs; a watch that ran well starts
//! the count again.

use std::time::Duration;

use serde_json::{Map, Value};
use tokio::io::{AsyncBufReadExt as _, BufReader};
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::{Event, Portos};

/// The route's native ID: the last part of its route ID
/// (`local:<installation>:<instance>:wifedive`).
const NATIVE_ID: &str = "wifedive";
/// A watch that ran this long was healthy, whatever ended it.
const HEALTHY: Duration = Duration::from_secs(10);

/// How long to wait before watching again, after `failures` watches in a
/// row ended unhealthy.
fn backoff(failures: u32) -> Duration {
    /// Seconds to wait, by unhealthy watches in a row; past the end, `LONGEST_WAIT_S`.
    const WAITS_S: [u64; 4] = [1, 1, 2, 5];
    const LONGEST_WAIT_S: u64 = 30;
    let wait = usize::try_from(failures).ok().and_then(|i| WAITS_S.get(i).copied());
    Duration::from_secs(wait.unwrap_or(LONGEST_WAIT_S))
}

/// What one line of `portos --json events` means for the call.
#[derive(Debug, PartialEq)]
pub enum Line {
    /// The wifedive route's attributes changed: these, of its `instance`.
    Attributes { instance: Option<String>, attributes: Map<String, Value> },
    /// The status may have changed unseen: events were missed, or an
    /// instance changed (this one, when it says which).
    Reread { instance: Option<String> },
    /// Nothing for the call.
    Other,
}

/// What `line` means for the call.
#[must_use]
pub fn line_of(line: &str) -> Line {
    let Ok(event) = serde_json::from_str::<Value>(line) else { return Line::Other };
    let instance = event.get("instance").and_then(Value::as_str).map(str::to_owned);
    match event.get("type").and_then(Value::as_str) {
        Some("gap") => Line::Reread { instance: None },
        Some("instance") => Line::Reread { instance },
        Some("attributes") => {
            let ours = event.get("route").and_then(Value::as_str).is_some_and(|r| r.rsplit(':').next() == Some(NATIVE_ID));
            match event.get("attributes").and_then(Value::as_object).filter(|a| ours && !a.is_empty()) {
                Some(attributes) => Line::Attributes { instance, attributes: attributes.clone() },
                None => Line::Other,
            }
        }
        _ => Line::Other,
    }
}

/// Watches until the droid goes away (`events` closed) or this task is
/// dropped, which kills the command.
pub async fn attributes(portos: Portos, events: mpsc::Sender<Event>) {
    let mut failures = 0;
    loop {
        match watch_once(&portos, &events).await {
            Ok(true) => failures = 0,
            Ok(false) => failures += 1,
            Err(Closed) => return,
        }
        tokio::time::sleep(backoff(failures)).await;
    }
}

/// The droid is gone.
struct Closed;

/// One run of `portos events`: whether it was healthy (it passed something
/// on, or ran a while) before it ended.
async fn watch_once(portos: &Portos, events: &mpsc::Sender<Event>) -> Result<bool, Closed> {
    let started = Instant::now();
    let mut child = match portos.attribute_events() {
        Ok(child) => child,
        Err(e) => {
            eprintln!("agent: [wifedive] cannot watch the call: {e}");
            return Ok(false);
        }
    };
    events.send(Event::Reread).await.map_err(|_| Closed)?;
    let mut passed = false;
    // The wifedive instance, once an attribute event has named it: other
    // instances' changes do not touch the call.
    let mut ours: Option<String> = None;
    if let Some(stdout) = child.stdout.take() {
        let mut lines = BufReader::new(stdout);
        let mut line = String::new();
        loop {
            line.clear();
            match lines.read_line(&mut line).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            let event = match line_of(line.trim()) {
                Line::Attributes { instance, attributes } => {
                    ours = instance.or(ours);
                    Event::Status { attributes, since: None }
                }
                Line::Reread { instance } if instance.is_none() || ours.is_none() || instance == ours => Event::Reread,
                Line::Reread { .. } | Line::Other => continue,
            };
            passed = true;
            events.send(event).await.map_err(|_| Closed)?;
        }
    }
    let status = child.wait().await.map_or_else(|e| e.to_string(), |s| s.to_string());
    eprintln!("agent: [wifedive] the call watch ended ({status}); watching again");
    Ok(passed || started.elapsed() >= HEALTHY)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn only_the_wifedive_routes_attribute_events_pass() {
        let line = |v: Value| line_of(&v.to_string());
        let ours = json!({"seq": 4, "type": "attributes", "instance": "wifedive", "route": "local:abc:wifedive:wifedive",
            "attributes": {"callState": "open", "busy": false}});
        let attributes = json!({"callState": "open", "busy": false}).as_object().cloned().unwrap_or_default();
        assert_eq!(line(ours), Line::Attributes { instance: Some("wifedive".into()), attributes });
        let droid =
            json!({"type": "attributes", "instance": "agent", "route": "local:abc:agent:assistant", "attributes": {"state": "listening"}});
        assert_eq!(line(droid), Line::Other);
        assert_eq!(line_of("Waiting for events; press Ctrl-C to stop."), Line::Other);
        assert_eq!(line_of(""), Line::Other);
    }

    /// Missed events and instance changes mean the status may have changed.
    #[test]
    fn gaps_and_instance_changes_ask_for_the_status() {
        assert_eq!(line_of(r#"{"type": "gap", "missed": 3}"#), Line::Reread { instance: None });
        let stopped = json!({"seq": 9, "type": "instance", "instance": "wifedive", "status": "stopped"});
        assert_eq!(line_of(&stopped.to_string()), Line::Reread { instance: Some("wifedive".into()) });
        assert_eq!(line_of(r#"{"type": "routes", "instance": "wifedive"}"#), Line::Other);
    }

    #[test]
    fn a_watch_that_keeps_ending_is_started_less_often() {
        let waits: Vec<u64> = (0..6).map(|n| backoff(n).as_secs()).collect();
        assert_eq!(waits, [1, 1, 2, 5, 30, 30]);
    }
}
