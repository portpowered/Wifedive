//! This process's log lines for `logs/subscribe`. The binary's log writer
//! calls [`publish`] for each line it writes; nothing is stored, so a
//! subscriber sees only lines written while it is subscribed.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Value, json};
use tokio::sync::broadcast;

/// Lines a slow subscriber may fall behind by before it is told it missed
/// some.
pub const LOG_BUFFER: usize = 1024;

static HUB: OnceLock<broadcast::Sender<Value>> = OnceLock::new();
static SEQ: AtomicU64 = AtomicU64::new(0);

fn hub() -> &'static broadcast::Sender<Value> {
    HUB.get_or_init(|| broadcast::channel(LOG_BUFFER).0)
}

/// Hands one written log line to the subscribers, as `{seq, text}`
/// without terminal colour codes or the trailing newline. Every line gets
/// a sequence number, subscribed or not.
pub fn publish(line: &str) {
    let seq = SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    if hub().receiver_count() > 0 {
        let _ = hub().send(json!({"seq": seq, "text": strip_ansi(line.trim_end())}));
    }
}

/// A receiver for the lines published from now on, and the last sequence
/// number published before it.
#[must_use]
pub fn subscribe() -> (broadcast::Receiver<Value>, u64) {
    let rx = hub().subscribe();
    (rx, SEQ.load(Ordering::SeqCst))
}

/// Removes ANSI escape sequences (`ESC [ ... letter`).
pub(crate) fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.next() == Some('[') {
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn lines_reach_subscribers_without_colour_codes() {
        use tokio::sync::broadcast::error::TryRecvError;
        // Other tests in this process publish too, some of them more than
        // the buffer holds; try again if the marker was crowded out.
        for _ in 0..10 {
            let (mut rx, before) = subscribe();
            publish("\u{1b}[32m INFO\u{1b}[0m lines-test-marker ready\n");
            loop {
                match rx.try_recv() {
                    Ok(line) if line["text"].as_str().unwrap().contains("lines-test-marker") => {
                        assert_eq!(line["text"], " INFO lines-test-marker ready");
                        assert!(line["seq"].as_u64().unwrap() > before);
                        return;
                    }
                    Ok(_) | Err(TryRecvError::Lagged(_)) => {}
                    Err(e) => {
                        assert!(matches!(e, TryRecvError::Empty), "{e:?}");
                        break;
                    }
                }
            }
        }
        panic!("the marker line never arrived");
    }
}
