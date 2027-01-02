//! The builder at work: one conversation with Codex for an app, another for each question of an app, all in one loop, so
//! that a question is answered while an app is being made.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use codex_jsonrpc::{Error, Message, RequestId};
use codex_types::Secret;
use droid_apps::files;
use droid_own::{Answer, Built, GUIDE, LONGEST_SOURCE, Order, Question, Site, try_out};
use portos_codex::client::{self, ClientError};
use portos_codex::protocol::{ToolCall, ToolContent, ToolResult};
use portos_codex::{ChildLauncher, ClientInfo, DynamicTool, Supervisor, SupervisorConfig, ThreadSettings};
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::task::JoinHandle;

use super::terminal::{Terminal, left};
use super::{Limits, Work, Workshop};

/// How often is looked at the time, the memory, and whether somebody still waits.
const LOOK: Duration = Duration::from_millis(250);
/// How often Codex may bring an app that does not pass.
const ROUNDS: u32 = 3;
/// The container may be this full, in percent, before the builder is ended.
const FULL: u64 = 80;
/// How many conversations one Codex program has before another takes its place. It forgets none while it runs.
const MOST_TALKS: u32 = 20;
/// The longest line to or from Codex: a picture of a camera goes in one.
const LINE: usize = 16 << 20;
/// How much of what an app keeps its author is shown.
const SHOWN: usize = 4000;
const APP: &str = "app.js";
const NOTHING: &str = "Nothing was changed. Try again";
const NO_ACCOUNT: &str = "building is not possible for now, because your owner's ChatGPT account was not accepted. Your apps still work";

const TOOLS: &str = "\n\nYou have two tools: `terminal` runs one command in the folder, and `look` shows you a picture from it. Each command \
starts anew in the folder, may take 60 seconds, and only what is in the folder stays. Nothing else works: you have no other tool. Begin \
app.js with a comment that has only the app's name, at most 20 letters, such as // Guitar. The droid cannot answer questions: decide yourself.";

/// Does what there is to do until nobody can ask for anything more.
pub(super) async fn work(workshop: &Workshop, mut todo: UnboundedReceiver<Work>) {
    let _ = std::fs::remove_dir_all(&workshop.work);
    let mut desk =
        Desk { workshop, codex: None, talks: 0, build: None, builds: 0, asked: None, waiting: VecDeque::new(), busy_at: Instant::now() };
    loop {
        tokio::select! {
            work = todo.recv() => match work {
                Some(Work::Make(order, site)) => desk.begin(order, site).await,
                Some(Work::Ask(question, tell)) => desk.waiting.push_back((question, tell, Instant::now())),
                None => break,
            },
            event = event(&mut desk.codex) => match event {
                Ok(message) => desk.hear(message).await,
                Err(why) => desk.lost(why).await,
            },
            done = step(&mut desk.build) => desk.stepped(done).await,
            () = tokio::time::sleep(LOOK) => {}
        }
        desk.look().await;
    }
    desk.end_build(Err("the session ended".into())).await;
    desk.close().await;
    let _ = std::fs::remove_dir_all(&workshop.work);
}

/// What Codex says next. Waits for ever while it does not run.
async fn event(codex: &mut Option<Supervisor>) -> Result<Message, Error> {
    match codex.as_mut().map(Supervisor::io) {
        None => std::future::pending().await,
        Some(Ok(io)) => io.next_event().await,
        Some(Err(_)) => Err(Error::Disconnected),
    }
}

/// What the build at hand did itself. Waits for ever while that is nothing.
async fn step(build: &mut Option<Build>) -> Done {
    match build.as_mut().and_then(|build| build.step.as_mut()) {
        Some(step) => step.await.unwrap_or_else(|_| Done::Tried(Err("the test hit a bug".into()))),
        None => std::future::pending().await,
    }
}

/// Something done beside the conversation.
enum Done {
    /// For this request of Codex.
    Tool(RequestId, ToolResult),
    /// The app passed, or why not.
    Tried(Result<Built, String>),
}

/// An app that is being made.
struct Build {
    site: Site,
    order: Order,
    since: Instant,
    folder: PathBuf,
    thread: String,
    turn: String,
    round: u32,
    /// What Codex wants done, after what is being done.
    calls: VecDeque<(RequestId, ToolCall)>,
    step: Option<JoinHandle<Done>>,
}

/// A question that is being answered.
struct Asked {
    tell: Sender<Answer>,
    until: Instant,
    thread: String,
    turn: String,
    said: String,
}

struct Desk<'a> {
    workshop: &'a Workshop,
    codex: Option<Supervisor>,
    /// How many conversations it has had.
    talks: u32,
    build: Option<Build>,
    builds: u32,
    asked: Option<Asked>,
    waiting: VecDeque<(Question, Sender<Answer>, Instant)>,
    busy_at: Instant,
}

/// Why Codex could not be asked, in words for the droid.
fn refused(error: &ClientError) -> String {
    tracing::warn!(%error, "Codex did not take a request");
    match error {
        ClientError::Refused(_) | ClientError::Unexpected => NO_ACCOUNT.into(),
        ClientError::Rpc(_) => format!("the builder did not answer. {NOTHING}"),
    }
}

/// Why a turn failed, in words for the droid.
fn failed(turn: &Value) -> String {
    let error = &turn["error"];
    let kind = match &error["codexErrorInfo"] {
        Value::String(kind) => kind.as_str(),
        Value::Object(kind) => kind.keys().next().map_or("other", String::as_str),
        _ => "other",
    };
    tracing::warn!(kind, "a turn of Codex failed");
    match kind {
        // OpenAI says when it resets, if it does.
        "usageLimitExceeded" => {
            let said: String = error["message"].as_str().unwrap_or_default().chars().filter(char::is_ascii).take(300).collect();
            format!("your owner's ChatGPT plan is used up for now. OpenAI says: {said}")
        }
        "unauthorized" => NO_ACCOUNT.into(),
        _ => format!("OpenAI's service did not finish it. {NOTHING}"),
    }
}

impl Desk<'_> {
    /// Starts Codex and signs it in, unless it runs.
    async fn open(&mut self) -> Result<&mut portos_codex::CodexIo, String> {
        if self.codex.is_none() {
            let started = Instant::now();
            let mut codex = self.start().await?;
            let token = Secret::new(self.workshop.token.clone());
            let io = codex.io().map_err(|e| e.to_string())?;
            let signed_in = client::login_with_tokens(io, &token, &self.workshop.account).await;
            if let Err(e) = signed_in {
                let _ = codex.shutdown().await;
                return Err(refused(&e));
            }
            tracing::info!(ms = started.elapsed().as_millis(), "Codex has started");
            (self.codex, self.talks) = (Some(codex), 0);
        }
        let io = self.codex.as_mut().ok_or(NOTHING)?.io();
        io.map_err(|e| e.to_string())
    }

    async fn start(&self) -> Result<Supervisor, String> {
        let not = |e: portos_codex::ProcessError| {
            tracing::warn!(error = %e, "Codex does not start");
            format!("the builder does not start. {NOTHING}")
        };
        make_private(&self.workshop.work).map_err(|e| format!("the builder has no room to work: {e}"))?;
        let mut config = SupervisorConfig::new(self.workshop.work.join("codex"));
        config.max_line_bytes = LINE;
        // What it says of its thinking comes in many pieces.
        config.max_notifications = 8192;
        // It reaches for nothing that it does not need.
        let off = ["features.apps", "features.plugins", "analytics.enabled"].map(|key| (key.to_owned(), "false".to_owned()));
        config.config_overrides = off.into_iter().chain(self.workshop.settings.iter().cloned()).collect();
        let info = ClientInfo::new("portos-droid", "Port OS droid", env!("CARGO_PKG_VERSION"));
        let launcher = ChildLauncher::new(&self.workshop.program, info).server_only().clear_env();
        let mut codex = Supervisor::new_child(config, launcher).map_err(not)?;
        codex.start().await.map_err(not)?;
        if let Some(pid) = codex.pid() {
            first_to_go(pid);
        }
        Ok(codex)
    }

    /// Ends Codex.
    async fn close(&mut self) {
        if let Some(mut codex) = self.codex.take()
            && let Err(e) = codex.shutdown().await
        {
            tracing::error!(error = %e, "Codex could not be ended");
        }
        let _ = std::fs::remove_dir_all(self.workshop.work.join("codex"));
    }

    /// Begins a conversation with these tools. Answers with its name.
    async fn talk(&mut self, tools: Vec<DynamicTool>) -> Result<String, String> {
        let io = self.open().await?;
        let thread = client::start_thread(io, &ThreadSettings::new(tools).only_own_tools()).await.map_err(|e| refused(&e))?;
        self.talks += 1;
        Ok(thread.thread.id)
    }

    /// Says something in a conversation. Answers with the name of the turn that it begins.
    async fn say(&mut self, thread: &str, input: Value) -> Result<String, String> {
        let io = self.open().await?;
        let params = json!({ "threadId": thread, "input": input });
        let id = io.begin_request("turn/start", &params).map_err(|e| refused(&e.into()))?;
        let reply = io.wait_reply_detailed(&id).await.map_err(|e| refused(&e.into()))?;
        Ok(reply.pointer("/turn/id").and_then(Value::as_str).unwrap_or_default().to_owned())
    }

    /// Has a turn ended that nobody waits for any more. Not waited for: what it still says is not listened to.
    fn interrupt(&mut self, thread: &str, turn: &str) {
        if let Some(Ok(io)) = self.codex.as_mut().map(Supervisor::io) {
            let _ = io.begin_request("turn/interrupt", &json!({ "threadId": thread, "turnId": turn }));
        }
    }

    async fn begin(&mut self, order: Order, site: Site) {
        // One at a time: the one before was called off.
        self.end_build(Err("another one was asked for".into())).await;
        self.builds += 1;
        let folder = self.workshop.work.join(format!("build-{}", self.builds));
        let begun = self.first_words(&order, &folder).await;
        match begun {
            Ok((thread, turn)) => {
                site.doing("writing it");
                let since = Instant::now();
                self.build = Some(Build { site, order, since, folder, thread, turn, round: 1, calls: VecDeque::new(), step: None });
            }
            Err(why) => {
                let _ = std::fs::remove_dir_all(&folder);
                site.done(Err(why));
            }
        }
    }

    async fn first_words(&mut self, order: &Order, folder: &Path) -> Result<(String, String), String> {
        let room = |e: std::io::Error| format!("the builder has no room to work: {e}");
        make_private(&self.workshop.work).and_then(|()| make_private(folder)).map_err(room)?;
        let works = self.terminal(folder).run("echo ready").await;
        if works != "ready\n" {
            tracing::error!(said = works, "the builder's terminal does not work");
            return Err(format!("the builder's terminal does not work. {NOTHING}"));
        }
        if let Some(present) = &order.present {
            std::fs::write(folder.join(APP), &present.source).map_err(room)?;
        }
        let tool = |name: &str, description: &str, argument: &str| DynamicTool {
            name: name.into(),
            description: description.into(),
            input_schema: json!({
                "type": "object", "properties": { argument: { "type": "string" } }, "required": [argument], "additionalProperties": false,
            }),
        };
        let tools = vec![
            tool("terminal", "Runs one shell command in the folder of the app and returns what it says.", "command"),
            tool("look", "Shows a PNG picture from the folder of the app.", "file"),
        ];
        let thread = self.talk(tools).await?;
        let turn = self.say(&thread, json!([{ "type": "text", "text": brief(order) }])).await?;
        Ok((thread, turn))
    }

    fn terminal(&self, folder: &Path) -> Terminal {
        let Workshop { walls, root, limits: Limits { command, .. }, .. } = self.workshop;
        Terminal { walls: walls.clone(), root: root.clone(), folder: folder.to_owned(), limit: *command }
    }

    /// Ends the build at hand, with all that it does.
    async fn end_build(&mut self, result: Result<Built, String>) {
        let Some(build) = self.build.take() else { return };
        if let Some(step) = build.step {
            step.abort();
            // Its sandbox is gone once it has ended.
            let _ = step.await;
        }
        if result.is_err() {
            self.interrupt(&build.thread, &build.turn);
        }
        let _ = std::fs::remove_dir_all(&build.folder);
        tracing::info!(secs = build.since.elapsed().as_secs(), round = build.round, ok = result.is_ok(), "a build has ended");
        build.site.done(result);
    }

    async fn hear(&mut self, message: Message) {
        match message {
            Message::Request { id, method, params } => self.asks_us(id, &method, params),
            Message::Notification { method, params, .. } => {
                let thread = params["threadId"].as_str();
                if let Some(asked) = self.asked.as_mut().filter(|asked| thread == Some(&asked.thread)) {
                    if method == "item/completed" && params["item"]["type"] == "agentMessage" {
                        params["item"]["text"].as_str().unwrap_or_default().clone_into(&mut asked.said);
                    } else if method == "turn/completed" {
                        let answer =
                            if params["turn"]["status"] == "completed" { Ok(asked.said.clone()) } else { Err(failed(&params["turn"])) };
                        self.answer(answer);
                    }
                } else if method == "turn/completed" && self.build.as_ref().is_some_and(|build| thread == Some(&build.thread)) {
                    if params["turn"]["status"] == "completed" { self.try_it() } else { self.end_build(Err(failed(&params["turn"]))).await }
                }
            }
            Message::Response { .. } | Message::Failure { .. } => {}
        }
    }

    /// Codex wants something done: with one of our tools, or what it has no right to.
    fn asks_us(&mut self, id: RequestId, method: &str, params: Value) {
        let call = (method == "item/tool/call").then_some(params).and_then(|params| serde_json::from_value::<ToolCall>(params).ok());
        if let (Some(call), Some(build)) = (call, &mut self.build)
            && call.thread_id == build.thread
        {
            build.calls.push_back((id, call));
            self.next_call();
        } else if let Some(Ok(io)) = self.codex.as_mut().map(Supervisor::io) {
            let _ = io.respond_error(&id, client::METHOD_NOT_FOUND, "There is no such thing here");
        }
    }

    fn next_call(&mut self) {
        let Some(build) = self.build.as_mut().filter(|build| build.step.is_none()) else { return };
        let Some((id, call)) = build.calls.pop_front() else { return };
        let folder = build.folder.clone();
        let argument = |name: &str| call.arguments[name].as_str().unwrap_or_default().to_owned();
        let (command, file) = (argument("command"), argument("file"));
        let work = match call.tool.as_str() {
            "terminal" => {
                build.site.doing(if command.contains("apptest") { "trying it out" } else { "writing it" });
                let terminal = self.terminal(&folder);
                tokio::spawn(async move {
                    let text = terminal.run(&command).await;
                    Done::Tool(id, ToolResult { content_items: vec![ToolContent::InputText { text }], success: true })
                })
            }
            "look" => {
                build.site.doing("looking at it");
                tokio::spawn(async move { Done::Tool(id, look_at(&folder, &file)) })
            }
            _ => tokio::spawn(async move { Done::Tool(id, text_result("There is no such tool", false)) }),
        };
        if let Some(build) = &mut self.build {
            build.step = Some(work);
        }
    }

    async fn stepped(&mut self, done: Done) {
        if let Some(build) = &mut self.build {
            build.step = None;
        }
        match done {
            Done::Tool(id, result) => {
                if let Some(Ok(io)) = self.codex.as_mut().map(Supervisor::io) {
                    // When it cannot be told, the connection is at its end.
                    let _ = io.respond(&id, &result);
                }
                self.next_call();
            }
            Done::Tried(Ok(built)) => self.end_build(Ok(built)).await,
            Done::Tried(Err(why)) => self.again(why).await,
        }
    }

    /// Codex says that the app is done: looks for itself.
    fn try_it(&mut self) {
        let Some(build) = &mut self.build else { return };
        build.site.doing("testing it");
        let (folder, request) = (build.folder.clone(), build.order.request.clone());
        let (old, saved) = build.order.present.as_ref().map(|present| (present.name.clone(), present.saved.clone())).unzip();
        build.step = Some(tokio::task::spawn_blocking(move || {
            Done::Tried(left(&folder, APP).and_then(|source| {
                let source = String::from_utf8(source).ok().filter(|source| source.len() <= LONGEST_SOURCE);
                let source = source.ok_or_else(|| format!("app.js is not text of at most {LONGEST_SOURCE} bytes"))?;
                try_out(&source, saved.flatten().as_deref())?;
                Ok(Built { name: name(&source).or(old).unwrap_or_else(|| first_words(&request)), source })
            }))
        }));
    }

    /// Has Codex repair what did not pass, unless it has had its rounds.
    async fn again(&mut self, why: String) {
        let Some(build) = &mut self.build else { return };
        if build.round >= ROUNDS {
            let why = format!("it still fails after {ROUNDS} rounds: {why}");
            return self.end_build(Err(why)).await;
        }
        build.round += 1;
        build.site.doing("repairing it");
        let text = format!("The app does not pass: {why}\nRepair it, try it again, and leave it in app.js.");
        let thread = build.thread.clone();
        match self.say(&thread, json!([{ "type": "text", "text": text }])).await {
            Ok(turn) => {
                if let Some(build) = &mut self.build {
                    build.turn = turn;
                }
            }
            Err(why) => self.end_build(Err(why)).await,
        }
    }

    fn answer(&mut self, answer: Answer) {
        if let Some(asked) = self.asked.take() {
            let _ = asked.tell.send(answer);
        }
    }

    async fn ask(&mut self, question: Question, tell: Sender<Answer>, until: Instant) {
        let text = format!(
            "{}\n\nAnswer with what was asked for and nothing else, in plain ASCII text without Markdown. You have no tools.",
            question.text
        );
        let mut input = vec![json!({ "type": "text", "text": text })];
        if let Some(frame) = question.picture {
            match files::png(&frame.rgba, (frame.width, frame.height)) {
                Ok(png) => input.push(json!({ "type": "image", "url": data_url(&png) })),
                Err(e) => {
                    let _ = tell.send(Err(format!("the camera's picture cannot be used: {e}")));
                    return;
                }
            }
        }
        let begun = async {
            let thread = self.talk(Vec::new()).await?;
            let turn = self.say(&thread, input.into()).await?;
            Ok::<_, String>((thread, turn))
        };
        match begun.await {
            Ok((thread, turn)) => self.asked = Some(Asked { tell, until, thread, turn, said: String::new() }),
            Err(why) => _ = tell.send(Err(why)),
        }
    }

    /// Codex has ended, or can no longer be understood.
    async fn lost(&mut self, why: Error) {
        tracing::warn!(error = %why, "Codex is gone");
        self.close().await;
        self.end_build(Err(format!("the builder broke off. {NOTHING}"))).await;
        self.answer(Err("the model was lost".into()));
    }

    /// Looks at the time, the memory, and who still waits.
    async fn look(&mut self) {
        let (limits, now) = (self.workshop.limits, Instant::now());
        if (self.build.is_some() || self.codex.is_some()) && used().is_some_and(|used| used >= FULL) {
            tracing::error!("the container's memory is nearly full: the builder is ended");
            self.end_build(Err(format!("it took too much memory. {NOTHING}"))).await;
            self.answer(Err("there is no memory left".into()));
            self.close().await;
        }
        match &self.build {
            Some(build) if build.site.called_off() => self.end_build(Err("it was stopped".into())).await,
            Some(build) if now >= build.since + limits.build => {
                let why = format!("it took longer than {} minutes. {NOTHING}", limits.build.as_secs() / 60);
                self.end_build(Err(why)).await;
            }
            _ => {}
        }
        if let Some(Asked { thread, turn, .. }) = self.asked.as_ref().filter(|asked| now >= asked.until) {
            let (thread, turn) = (thread.clone(), turn.clone());
            self.interrupt(&thread, &turn);
            self.answer(Err("the model took too long".into()));
        }
        while self.asked.is_none()
            && let Some((question, tell, since)) = self.waiting.pop_front()
        {
            if since + limits.question > now {
                self.ask(question, tell, since + limits.question).await;
            }
        }
        if self.build.is_some() || self.asked.is_some() {
            self.busy_at = now;
        } else if self.codex.is_some() && (now >= self.busy_at + limits.idle || self.talks >= MOST_TALKS) {
            self.close().await;
        }
    }
}

/// What Codex is told of an order.
fn brief(order: &Order) -> String {
    let mut text = format!("{GUIDE}{TOOLS}\n\n");
    let Some(present) = &order.present else {
        text.push_str("What the droid asks for:\n");
        text.push_str(&order.request);
        return text;
    };
    let _ = writeln!(text, "This is a change. The app {:?} is in app.js already. Keep what the droid does not speak of.", present.name);
    if let Some(why) = &present.failed {
        let _ = writeln!(text, "It stopped with this error: {why}");
    }
    if let Some(saved) = &present.saved {
        let start: String = saved.chars().take(SHOWN).collect();
        let more = if start.len() < saved.len() { " (only its start)" } else { "" };
        let _ = writeln!(text, "It has saved this, which host.load() gives and the changed app must still take{more}: {start}");
    }
    text.push_str("What the droid wants changed:\n");
    text.push_str(&order.request);
    text
}

/// The name in the comment that an app begins with.
fn name(source: &str) -> Option<String> {
    let line = source.trim_start_matches('\u{feff}').trim_start().lines().next()?.strip_prefix("//")?.trim();
    (!line.is_empty() && line.chars().count() <= 24).then(|| line.to_owned())
}

/// A name for an app whose author gave it none.
fn first_words(request: &str) -> String {
    let words: Vec<&str> = request.split_whitespace().take(3).collect();
    words.join(" ").chars().take(20).collect()
}

fn data_url(png: &[u8]) -> String {
    format!("data:image/png;base64,{}", STANDARD.encode(png))
}

fn text_result(text: impl Into<String>, success: bool) -> ToolResult {
    ToolResult { content_items: vec![ToolContent::InputText { text: text.into() }], success }
}

fn look_at(folder: &Path, file: &str) -> ToolResult {
    match left(folder, file) {
        Ok(png) if png.starts_with(b"\x89PNG\r\n") => {
            ToolResult { content_items: vec![ToolContent::InputImage { image_url: data_url(&png) }], success: true }
        }
        Ok(_) => text_result(format!("{file} is not a PNG picture"), false),
        Err(why) => text_result(why, false),
    }
}

/// A folder that only this user can read, unless it is there.
fn make_private(folder: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    match builder.create(folder) {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => Err(e),
        _ => Ok(()),
    }
}

/// How full this machine's memory is, in percent. What is in `/tmp` of a container counts.
fn used() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let of = |name: &str| text.lines().find_map(|line| line.strip_prefix(name)?.split_whitespace().next()?.parse::<u64>().ok());
    let (total, free) = (of("MemTotal:")?, of("MemAvailable:")?);
    Some(100 - (free.min(total) * 100).checked_div(total)?)
}

/// Should the memory run out all the same, the kernel ends this one and not the droid.
fn first_to_go(pid: u32) {
    let _ = std::fs::write(format!("/proc/{pid}/oom_score_adj"), "1000");
}

#[cfg(test)]
mod tests {
    use droid_own::Present;

    use super::*;

    #[test]
    fn an_app_has_the_name_that_it_begins_with() {
        assert_eq!(name("// Guitar\napp = {}").as_deref(), Some("Guitar"));
        for none in ["app = {}", "//\napp = {}", "// This is an app that does a lot of things\napp = {}", ""] {
            assert_eq!(name(none), None);
        }
        assert_eq!(first_words("make  me a very long guitar"), "make me a");
    }

    #[test]
    fn a_change_is_told_with_what_the_app_is_and_keeps() {
        let present =
            Present { name: "Guitar".into(), source: "SOURCE".into(), saved: Some("7".repeat(SHOWN + 1)), failed: Some("oh no".into()) };
        let text = brief(&Order { request: "bigger".into(), present: Some(present) });
        assert!(text.contains("\"Guitar\"") && text.contains("oh no") && text.contains("only its start") && text.ends_with("bigger"));
        assert!(!text.contains("SOURCE"), "it finds that in its folder");
        assert!(brief(&Order { request: "a guitar".into(), present: None }).ends_with("asks for:\na guitar"));
    }

    #[test]
    fn a_failure_says_what_the_droid_can_do() {
        let turn = |info: Value| failed(&json!({ "error": { "message": "Try again at 5 PM.", "codexErrorInfo": info } }));
        assert!(turn(json!("usageLimitExceeded")).ends_with("Try again at 5 PM."));
        assert_eq!(turn(json!("unauthorized")), NO_ACCOUNT);
        assert!(turn(json!({ "httpConnectionFailed": {} })).ends_with(NOTHING));
    }
}
