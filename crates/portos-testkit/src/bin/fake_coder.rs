//! `portos-fake-coder`: a stand-in for `codex-app-server` that does what a test wrote down, for the builder of a
//! droid's own apps.
//!
//! `-c fake=DIR` names a folder. `DIR/turns.json` has a list of steps for each `turn/start`, in the order in which these
//! come, whatever conversation each is in:
//!
//! - `{"tool": {"name": .., "arguments": ..}}` calls a tool of the client, and goes on once that has answered;
//! - `{"ask": "some/method"}` asks the client for something else, and goes on once it has answered;
//! - `{"say": ".."}` is a whole message of the agent, `{"done": true}` ends the turn, `{"fail": {..}}` ends it with that
//!   error, and `{"exit": true}` ends the program;
//! - after the last step nothing more comes.
//!
//! Every line that it gets is appended to `DIR/heard.jsonl`, and its arguments, its environment and its process ID are
//! put first there.

use std::collections::HashMap;
use std::io::{BufRead as _, Write as _};
use std::path::PathBuf;

use serde_json::{Value, json};

/// What is still to come of a turn, the next step last.
struct Turn {
    thread: Value,
    id: String,
    steps: Vec<Value>,
}

fn send(message: &Value) {
    let mut out = std::io::stdout().lock();
    if writeln!(out, "{message}").and_then(|()| out.flush()).is_err() {
        std::process::exit(0);
    }
}

/// Goes on with a turn until it waits for an answer, which is to have the ID that is returned.
fn go_on(mut turn: Turn, asked: &mut u32) -> Option<(String, Turn)> {
    while let Some(step) = turn.steps.pop() {
        let of = |status: &str, error: &Value| json!({ "method": "turn/completed", "params": { "threadId": turn.thread, "turn": { "id": turn.id, "status": status, "error": error } } });
        if step["exit"] == true {
            std::process::exit(1);
        } else if step["done"] == true {
            send(&of("completed", &Value::Null));
        } else if !step["fail"].is_null() {
            send(&of("failed", &step["fail"]));
        } else if !step["say"].is_null() {
            let item = json!({ "type": "agentMessage", "id": "m", "text": step["say"] });
            send(&json!({ "method": "item/completed", "params": { "threadId": turn.thread, "turnId": turn.id, "item": item } }));
        } else {
            *asked += 1;
            let id = format!("ask-{asked}");
            let tool = json!({
                "threadId": turn.thread, "turnId": turn.id, "callId": id, "tool": step["tool"]["name"], "arguments": step["tool"]["arguments"],
            });
            let method = step["ask"].as_str().unwrap_or("item/tool/call");
            send(&json!({ "id": id, "method": method, "params": tool }));
            return Some((id, turn));
        }
    }
    None
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(dir) = args.iter().find_map(|arg| arg.strip_prefix("fake=")).map(PathBuf::from) else {
        eprintln!("no -c fake=DIR");
        std::process::exit(2);
    };
    let Ok(mut heard) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("heard.jsonl")) else { std::process::exit(2) };
    let vars: HashMap<String, String> = std::env::vars().collect();
    let _ = writeln!(heard, "{}", json!({ "args": args, "env": vars, "pid": std::process::id() }));
    let script = std::fs::read_to_string(dir.join("turns.json")).ok().and_then(|text| serde_json::from_str(&text).ok());
    let mut turns = Vec::<Vec<Value>>::into_iter(script.unwrap_or_default());
    let mut waiting: HashMap<String, Turn> = HashMap::new();
    let (mut threads, mut begun, mut asked) = (0, 0, 0);
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        let _ = writeln!(heard, "{line}");
        let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
        let id = &message["id"];
        let Some(method) = message["method"].as_str() else {
            let next = id.as_str().and_then(|id| waiting.remove(id)).and_then(|turn| go_on(turn, &mut asked));
            waiting.extend(next);
            continue;
        };
        if id.is_null() {
            continue;
        }
        let result = match method {
            "initialize" => json!({ "userAgent": "portos-fake-coder/0" }),
            "account/login/start" => json!({ "type": "chatgptAuthTokens" }),
            "thread/start" => {
                threads += 1;
                json!({ "thread": { "id": format!("thread-{threads}") } })
            }
            "turn/start" => {
                begun += 1;
                json!({ "turn": { "id": format!("turn-{begun}"), "status": "inProgress" } })
            }
            _ => json!({}),
        };
        send(&json!({ "id": id, "result": result }));
        if method == "turn/start" {
            let mut steps = turns.next().unwrap_or_default();
            steps.reverse();
            let turn = Turn { thread: message["params"]["threadId"].clone(), id: format!("turn-{begun}"), steps };
            waiting.extend(go_on(turn, &mut asked));
        }
    }
}
