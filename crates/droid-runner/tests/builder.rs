//! Who makes the droid's own apps, with a program in Codex's place that does what the test wrote down, and a script in
//! place of Cloud Run's sandbox. The last test is with the real ones.

#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used, clippy::panic)]

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use droid_own::{Asks as _, Built, Job, Maker as _, News, Order, Present, Question};
use droid_runner::serve::builder::terminal::Walls;
use droid_runner::serve::builder::{Builder, Limits, Workshop};
use portos_testkit::workspace_bin;
use serde_json::{Value, json};

const DEADLINE: Duration = Duration::from_secs(30);
const APP: &str = "// Counter\nlet n = 0; app = { draw(c) { c.button('More', 10, 10, 200, 60) }, press() { n++ } };\n";

/// Runs what comes after `--` in the folder that is mounted, and writes down how it was called.
const SANDBOX: &str = r#"#!/bin/sh
PATH=/usr/bin:/bin; here=$(dirname "$0"); echo "$*" | head -1 >> "$here/sandbox.log"
[ "$1" = do ] || exit 0
while [ "$1" != -- ]; do
  case "$1" in type=bind,source=*) folder=${1#type=bind,source=}; folder=${folder%,destination=/work};; esac
  shift
done
shift; cd "$folder" && exec "$@"
"#;

struct Rig {
    dir: tempfile::TempDir,
    builder: Option<Builder>,
}

fn rig(turns: &Value, limits: Limits) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("turns.json"), turns.to_string()).unwrap();
    let sandbox = dir.path().join("sandbox");
    std::fs::write(&sandbox, SANDBOX).unwrap();
    std::fs::set_permissions(&sandbox, std::fs::Permissions::from_mode(0o755)).unwrap();
    let builder = Builder::new(Workshop {
        program: workspace_bin("portos-fake-coder"),
        walls: Walls::CloudRun(sandbox),
        root: "/the/root".into(),
        work: dir.path().join("work"),
        token: "the-token".into(),
        account: "the-account".into(),
        settings: vec![("fake".into(), dir.path().display().to_string())],
        limits,
    });
    Rig { dir, builder: Some(builder) }
}

fn order(present: Option<Present>) -> Order {
    Order { request: "count my clicks".into(), present }
}

/// What the maker said, to the end.
fn ended(job: &Job) -> (Vec<String>, Result<Built, String>) {
    let mut doing = Vec::new();
    let deadline = Instant::now() + DEADLINE;
    loop {
        match job.hear() {
            Some(News::Doing(what)) => doing.push(what),
            Some(News::Done(result)) => return (doing, result),
            None => {
                assert!(Instant::now() < deadline, "the builder does not end: {doing:?}");
                std::thread::sleep(Duration::from_millis(5)); // a poll interval inside a deadline loop
            }
        }
    }
}

fn until(what: &str, mut is: impl FnMut() -> bool) {
    let deadline = Instant::now() + DEADLINE;
    while !is() {
        assert!(Instant::now() < deadline, "no {what}");
        std::thread::sleep(Duration::from_millis(5)); // a poll interval inside a deadline loop
    }
}

impl Rig {
    fn builder(&self) -> &Builder {
        self.builder.as_ref().unwrap()
    }

    fn make(&self, present: Option<Present>) -> Job {
        let (job, site) = Job::new();
        self.builder().make(order(present), site);
        job
    }

    /// What the program got, the first line of each start of it among that.
    fn heard(&self) -> Vec<Value> {
        let text = std::fs::read_to_string(self.dir.path().join("heard.jsonl")).unwrap_or_default();
        text.lines().filter_map(|line| serde_json::from_str(line).ok()).collect()
    }

    fn turns(&self) -> Vec<Value> {
        self.heard().into_iter().filter(|m| m["method"] == "turn/start").map(|m| m["params"]["input"].clone()).collect()
    }

    /// The answers to what the program asked for, in order.
    fn answers(&self) -> Vec<Value> {
        self.heard().into_iter().filter(|m| m["id"].as_str().is_some_and(|id| id.starts_with("ask-"))).collect()
    }

    fn runs(&self) -> Vec<bool> {
        let pids = self.heard().into_iter().filter_map(|m| m["pid"].as_u64());
        pids.map(|pid| {
            // One that has ended but was not waited for yet does not run.
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
            stat.rsplit(')').next().is_some_and(|rest| !rest.is_empty() && !rest.trim_start().starts_with('Z'))
        })
        .collect()
    }

    /// The first words of each call of the sandbox program.
    fn sandbox(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.path().join("sandbox.log")).unwrap_or_default().lines().map(str::to_owned).collect()
    }
}

fn terminal(command: &str) -> Value {
    json!({ "tool": { "name": "terminal", "arguments": { "command": command } } })
}

fn look(file: &str) -> Value {
    json!({ "tool": { "name": "look", "arguments": { "file": file } } })
}

fn writes(app: &str) -> Value {
    terminal(&format!("cat > app.js <<'END'\n{app}END\n"))
}

fn said(answer: &Value) -> &str {
    answer["result"]["contentItems"][0]["text"].as_str().unwrap_or_default()
}

#[test]
fn an_app_is_made_repaired_and_handed_over() {
    let turns = json!([
        [terminal("echo hello; exit 3"), { "ask": "item/commandExecution/requestApproval" }, writes("app = {"), { "done": true }],
        [writes(APP), { "say": "It is done" }, { "done": true }],
    ]);
    let mut rig = rig(&turns, Limits::default());
    let (doing, built) = ended(&rig.make(None));
    assert_eq!(built, Ok(Built { name: "Counter".into(), source: APP.into() }), "{doing:?}");
    assert!(doing.contains(&"testing it".into()) && doing.contains(&"repairing it".into()), "{doing:?}");

    let heard = rig.heard();
    let start = &heard[0];
    assert!(!start.to_string().contains("the-token") && !start["env"].as_object().unwrap().contains_key("PATH"), "{start}");
    for off in ["features.apps=false", "features.plugins=false", "analytics.enabled=false"] {
        assert!(start["args"].as_array().unwrap().contains(&off.into()), "{start}");
    }
    let signed_in = heard.iter().filter(|m| m.to_string().contains("the-token")).map(|m| m["method"].clone());
    assert_eq!(signed_in.collect::<Vec<_>>(), ["account/login/start"]);
    let first = rig.turns()[0][0]["text"].as_str().unwrap().to_owned();
    assert!(first.starts_with(droid_own::GUIDE) && first.ends_with("count my clicks"), "{first}");
    assert!(rig.turns()[1][0]["text"].as_str().unwrap().contains("does not pass"));
    let answers = rig.answers();
    assert_eq!(said(&answers[0]), "hello\n(exit status: 3)");
    assert_eq!(answers[1]["error"]["code"], -32601, "it has no right to anything else");

    // Every command had a sandbox of its own, with its folder and nothing else, and each was removed.
    let calls = rig.sandbox();
    let (runs, deletes): (Vec<_>, Vec<_>) = calls.iter().partition(|call| call.starts_with("do "));
    assert_eq!((runs.len(), deletes.len()), (4, 4), "{calls:?}");
    for (run, delete) in runs.iter().zip(deletes) {
        let words: Vec<_> = run.split(' ').collect();
        assert_eq!(*delete, format!("delete --force {}", words[2]));
        let work = rig.dir.path().join("work/build-1");
        let mount = format!("type=bind,source={},destination=/work", work.display());
        assert_eq!(words[3..11], ["--rootfs", "/the/root", "--mount", &mount, "--workdir", "/work", "--stdin=false", "--"], "{run}");
    }
    assert!(!rig.dir.path().join("work/build-1").exists());
    rig.builder = None;
    assert_eq!(rig.runs(), [false]);
    assert!(!rig.dir.path().join("work").exists());
}

#[test]
fn a_change_finds_the_app_and_a_look_only_what_a_command_left() {
    let png = "printf '\\211PNG\\r\\n\\032\\n' > a.png; ln -s /etc/passwd b.png; cat app.js";
    let turns = json!([[terminal(png), look("a.png"), look("b.png"), look("../turns.json"), look("app.js"), { "done": true }]]);
    let rig = rig(&turns, Limits::default());
    let present = Present { name: "My old app".into(), source: APP.replace("// Counter\n", ""), saved: Some("7".into()), failed: None };
    let (_, built) = ended(&rig.make(Some(present.clone())));
    assert_eq!(built, Ok(Built { name: "My old app".into(), source: present.source.clone() }), "it keeps its name");
    let answers = rig.answers();
    assert_eq!(said(&answers[0]), present.source);
    assert_eq!(answers[1]["result"]["contentItems"][0]["imageUrl"], "data:image/png;base64,iVBORw0KGgo=");
    for answer in &answers[2..] {
        assert!(answer["result"]["success"] == false && !answer.to_string().contains("root:"), "{answer}");
    }
}

#[test]
fn a_question_is_answered_while_an_app_is_made_and_what_is_called_off_ends() {
    let turns = json!([[terminal("echo > began; exec sleep 100")], [{ "say": "Blue" }, { "done": true }]]);
    let rig = rig(&turns, Limits::default());
    let job = rig.make(None);
    until("the command", || rig.dir.path().join("work/build-1/began").exists());
    let answer = rig.builder().ask(Question { text: "What color is the sky?".into(), picture: None });
    assert_eq!(answer.recv_timeout(DEADLINE).unwrap(), Ok("Blue".into()));
    assert!(rig.turns()[1][0]["text"].as_str().unwrap().starts_with("What color is the sky?"));
    drop(job);
    until("the end of the sandbox", || rig.sandbox().last().is_some_and(|call| call.starts_with("delete")));
    until("the end of its turn", || rig.heard().iter().any(|m| m["method"] == "turn/interrupt" && m["params"]["turnId"] == "turn-1"));
    until("the end of its folder", || !rig.dir.path().join("work/build-1").exists());
    assert_eq!(rig.runs(), [true], "it waits for more");
}

#[test]
fn what_goes_wrong_is_said_and_the_next_order_begins_anew() {
    let used_up = json!({ "message": "Try again at 5 PM.", "codexErrorInfo": "usageLimitExceeded" });
    let turns = json!([[{ "fail": used_up }], [{ "exit": true }]]);
    let rig = rig(&turns, Limits::default());
    for _ in 0..2 {
        let (_, built) = ended(&rig.make(None));
        assert!(built.as_ref().is_err_and(|why| why.contains("plan is used up") && why.ends_with("Try again at 5 PM.")), "{built:?}");
        let (_, built) = ended(&rig.make(None));
        assert!(built.as_ref().is_err_and(|why| why.contains("broke off")), "{built:?}");
    }
    assert_eq!(rig.runs(), [false, false]);
}

#[test]
fn an_app_that_never_passes_is_given_up_after_three_rounds() {
    let round = json!([writes("app = {"), { "done": true }]);
    let rig = rig(&json!([round, round, round, round]), Limits::default());
    let (_, built) = ended(&rig.make(None));
    assert!(built.as_ref().is_err_and(|why| why.starts_with("it still fails after 3 rounds")), "{built:?}");
    assert_eq!(rig.turns().len(), 3);
}

#[test]
fn nothing_goes_on_longer_than_it_may() {
    let (short, long) = (Duration::from_millis(300), Duration::from_mins(2));
    let turns = json!([[terminal("echo on; exec sleep 100")], []]);
    let mut slow = rig(&turns, Limits { build: long, command: short, question: short, idle: long });
    let job = slow.make(None);
    until("the answer", || !slow.answers().is_empty());
    assert!(said(&slow.answers()[0]).contains("(stopped after"), "{:?}", slow.answers());
    let answer = slow.builder().ask(Question { text: "Why?".into(), picture: None });
    assert_eq!(answer.recv_timeout(DEADLINE).unwrap(), Err("the model took too long".into()));
    assert_eq!(slow.runs(), [true]);
    // The droid's end is the end of what is being made.
    slow.builder = None;
    assert!(ended(&job).1.is_err());
    assert_eq!(slow.runs(), [false]);

    let brief = rig(&turns, Limits { build: Duration::from_secs(1), command: long, question: long, idle: short });
    let (_, built) = ended(&brief.make(None));
    assert!(built.as_ref().is_err_and(|why| why.contains("took longer")), "{built:?}");
    until("the end of the program", || !brief.runs().contains(&true));
}

/// A model in place of `OpenAI`'s: answers each request with the next of these items. What it was sent is kept.
fn model(items: Vec<Value>) -> (String, Arc<Mutex<Vec<String>>>) {
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", server.local_addr().unwrap());
    let got = Arc::<Mutex<Vec<String>>>::default();
    let keep = Arc::clone(&got);
    std::thread::spawn(move || {
        let mut items = items.into_iter();
        for stream in server.incoming() {
            let mut stream = stream.unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap());
            let (mut first, mut length) = (String::new(), 0);
            lines.read_line(&mut first).unwrap();
            loop {
                let mut line = String::new();
                lines.read_line(&mut line).unwrap();
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
                if line.trim().is_empty() {
                    break;
                }
            }
            let mut body = vec![0; length];
            lines.read_exact(&mut body).unwrap();
            let (kind, text) = if first.starts_with("POST") && first.contains("/responses") {
                keep.lock().unwrap().push(String::from_utf8_lossy(&body).into_owned());
                let usage = json!({ "input_tokens": 1, "output_tokens": 1, "total_tokens": 2 });
                let events = [
                    json!({ "type": "response.created", "response": { "id": "r" } }),
                    json!({ "type": "response.output_item.done", "item": items.next().unwrap() }),
                    json!({ "type": "response.completed", "response": { "id": "r", "usage": usage } }),
                ];
                ("200 OK", events.map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap())).concat())
            } else {
                ("404 Not Found", String::new())
            };
            let head = format!(
                "HTTP/1.1 {kind}\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                text.len()
            );
            stream.write_all((head + &text).as_bytes()).unwrap();
        }
    });
    (url, got)
}

/// With the real Codex program and a real sandbox, as after either has changed: `BUILDER_FOLDER` has what the image
/// has there (docker/droid-runner/README.md), and bubblewrap is installed.
#[test]
#[ignore = "needs OpenAI's codex-app-server"]
fn the_real_program_makes_an_app_with_our_two_tools() {
    let folder = PathBuf::from(std::env::var("BUILDER_FOLDER").unwrap());
    let call = |id: u32, name: &str, arguments: Value| json!({ "type": "function_call", "id": format!("f{id}"), "call_id": format!("c{id}"), "name": name, "arguments": arguments.to_string() });
    let words = json!({ "type": "message", "id": "m", "role": "assistant", "content": [{ "type": "output_text", "text": "Done" }] });
    let walls = "ls -d /home /root; cat /proc/1/environ | wc -c; id -u; wget -T 2 -q -O- http://127.0.0.1 || echo no network; env";
    let app = format!("cat > app.js <<'END'\n{APP}END\napptest app.js");
    let (url, got) = model(vec![
        call(1, "terminal", json!({ "command": walls })),
        call(2, "terminal", json!({ "command": app })),
        call(3, "look", json!({ "file": "start.png" })),
        call(4, "exec_command", json!({ "cmd": "cat /etc/passwd" })),
        words,
    ]);
    let token = |claims: Value| {
        use base64::Engine as _;
        let part = |value: Value| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(value.to_string());
        format!("{}.{}.c2ln", part(json!({ "alg": "none" })), part(claims))
    };
    let claims = json!({ "exp": 4_000_000_000_u64, "email": "droid@example.com",
        "https://api.openai.com/auth": { "chatgpt_account_id": "the-account", "chatgpt_plan_type": "pro" } });
    let provider =
        format!("{{name=\"m\",base_url=\"{url}/v1\",wire_api=\"responses\",requires_openai_auth=true,supports_websockets=false}}");
    let dir = tempfile::tempdir().unwrap();
    let builder = Builder::new(Workshop {
        program: folder.join("codex-app-server"),
        walls: Walls::Bubblewrap("/usr/bin/bwrap".into()),
        root: folder.join("root"),
        work: dir.path().join("work"),
        token: token(claims),
        account: "the-account".into(),
        settings: [
            ("model_provider", "\"m\"".to_owned()),
            ("model_providers.m", provider),
            ("chatgpt_base_url", format!("\"{url}/backend-api\"")),
            ("features.enable_request_compression", "false".to_owned()),
        ]
        .map(|(key, value)| (key.to_owned(), value))
        .into(),
        limits: Limits::default(),
    });
    let (job, site) = Job::new();
    builder.make(order(None), site);
    let (doing, built) = ended(&job);
    let got = got.lock().unwrap();
    assert_eq!(built, Ok(Built { name: "Counter".into(), source: APP.into() }), "{doing:?} {got:?}");
    let last: Value = serde_json::from_str(got.last().unwrap()).unwrap();
    let output = |id: &str| {
        last["input"].as_array().unwrap().iter().find(|i| i["call_id"] == id && !i["output"].is_null()).unwrap()["output"].to_string()
    };
    println!("{}\n{}\n{}", output("c1"), output("c2"), output("c4"));
    assert!(output("c1").contains("no network") && !output("c1").contains("CODEX"), "{}", output("c1"));
    assert!(output("c3").contains("data:image/png;base64,"));
    assert!(!output("c4").contains("root:"), "{}", output("c4"));
    drop(builder);
    assert!(!Path::new(&dir.path().join("work")).exists());
}
