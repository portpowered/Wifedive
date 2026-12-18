//! Pack display fields before JSON serialization. A page may end inside a task or a note.
//! The next page flags the matching fragment so the reader can concatenate its text.

use std::collections::{HashMap, VecDeque};

use serde_json::{Value, json};

use super::StoreState;

pub(super) type Pages = VecDeque<Value>;

// Leave 256 KiB of the 1 MiB frame for both RPC envelopes, route metadata and the cursor.
// Each task or note reserves more than its fixed JSON fields, punctuation and separator.
const BUDGET: usize = 768 * 1024;
const RECORD: usize = 96;
// RFC 8259 §7, one JSON Unicode escape for a control character.
const CONTROL_ESCAPE: usize = r"\u0000".len();

pub(super) fn project(state: &StoreState) -> Pages {
    let mut notes = HashMap::<u64, VecDeque<&Value>>::new();
    for file in &state.files {
        if let Some(owner) = file["owner_task_id"].as_u64() {
            notes.entry(owner).or_default().push_back(file);
        }
    }
    let mut out = Builder { pages: Pages::new(), tasks: Vec::new(), left: BUDGET };
    for task in &state.tasks {
        let Some(status @ ("active" | "queued" | "done")) = task["state"].as_str() else { continue };
        let title = task["title"].as_str().filter(|t| !t.is_empty()).or_else(|| task["request"].as_str()).unwrap_or_default();
        let owned = task["id"].as_u64().and_then(|id| notes.remove(&id)).unwrap_or_default();
        out.task(status, title, owned);
    }
    out.flush();
    out.pages
}

struct Builder {
    pages: Pages,
    tasks: Vec<Value>,
    left: usize,
}

impl Builder {
    fn flush(&mut self) {
        if !self.tasks.is_empty() {
            let mut page = json!({});
            page["tasks"] = Value::Array(std::mem::take(&mut self.tasks));
            self.pages.push_back(page);
            self.left = BUDGET;
        }
    }

    fn task(&mut self, status: &str, mut title: &str, files: VecDeque<&Value>) {
        let mut continued = false;
        let mut notes = files.into_iter().map(Note::from);
        let mut note = notes.next();
        loop {
            if self.left < 2 * RECORD {
                self.flush();
            }
            self.left -= RECORD;
            let part = take_text(&mut title, &mut self.left);
            let mut task = json!({"state": status, "title": part});
            if continued {
                task["continued"] = json!(true);
            }
            let mut shown = Vec::new();
            while title.is_empty() && self.left >= RECORD {
                let Some(current) = note.as_mut() else { break };
                self.left -= RECORD;
                shown.push(current.fragment(&mut self.left));
                if !current.complete() {
                    break;
                }
                note = notes.next();
            }
            task["notes"] = Value::Array(shown);
            self.tasks.push(task);
            if title.is_empty() && note.is_none() {
                return;
            }
            self.flush();
            continued = true;
        }
    }
}

enum Note<'a> {
    Unavailable,
    Text { title: &'a str, body: &'a str, continued: bool },
}

impl<'a> From<&'a Value> for Note<'a> {
    fn from(file: &'a Value) -> Self {
        match (file["title"].as_str(), file["body"].as_str()) {
            (Some(title), Some(body)) => Self::Text { title, body, continued: false },
            _ => Self::Unavailable,
        }
    }
}

impl Note<'_> {
    fn fragment(&mut self, left: &mut usize) -> Value {
        let Self::Text { title, body, continued } = self else { return json!({"available": false}) };
        let mut note = json!({"title": take_text(title, left), "body": take_text(body, left)});
        if *continued {
            note["continued"] = json!(true);
        }
        *continued = true;
        note
    }

    fn complete(&self) -> bool {
        match self {
            Self::Unavailable => true,
            Self::Text { title, body, .. } => title.is_empty() && body.is_empty(),
        }
    }
}

// serde_json escapes control bytes as at most six ASCII bytes. All other UTF-8
// is sent verbatim apart from the quote and backslash. Never split a code point.
fn take_text<'a>(text: &mut &'a str, left: &mut usize) -> &'a str {
    let mut end = 0;
    for ch in text.chars() {
        let cost = match ch {
            '\0'..='\x1f' => CONTROL_ESCAPE,
            '"' | '\\' => 2,
            _ => ch.len_utf8(),
        };
        if cost > *left {
            break;
        }
        *left -= cost;
        end += ch.len_utf8();
    }
    let (part, rest) = text.split_at(end);
    *text = rest;
    part
}
