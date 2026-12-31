//! `portos wifedive`: a Wifedive call on this computer, through the running daemon's local API
//! (`message/dispatch` on the `wifedive` route), so no window of its own opens. A call lives in
//! the daemon's worker: a temporary runtime would end it as the command returns, so these
//! commands need a daemon.

use clap::Subcommand;
use portos_config::Home;
use portos_jsonrpc::{RpcError, error_codes};
use serde_json::{Value, json};

mod analytics;
mod history;
mod setup;
mod timeline;
pub(crate) use setup::{finish_voice_default, record_droid_install, require_route};

pub use analytics::store_opt_out;

use crate::client::{Client, Need};
use crate::exit::{self, Failure};
use crate::output::Out;

/// The route the commands go to: the Wifedive plugin's one route, by its native ID.
const TARGET: &str = "wifedive";

#[derive(Subcommand)]
pub enum WifediveCmd {
    /// Start a call. Only one runs at a time: a second start exits 7.
    Start {
        /// Save the call locally, including screen, audio and text.
        #[arg(long)]
        record: bool,
    },
    /// End the call (gracefully: it says goodbye to the server first).
    Stop,
    /// Say TEXT in the call, as typed text; starts a call first when none runs.
    Say {
        /// What to say (at most 8192 bytes of UTF-8).
        text: String,
        /// Save the call locally if this command starts it.
        #[arg(long)]
        record: bool,
    },
    /// Show the call state, connect timings, queue overflow, video restarts and action latency.
    Status,
    /// Forget saved tasks, notes and conversation history. Keep recordings and the call list.
    ForgetHistory {
        /// Confirm that the next call should start fresh.
        #[arg(long)]
        yes: bool,
    },
    /// Delete saved Wifedive data on this computer, including all recordings.
    DeleteData {
        /// Confirm deletion, including recorded screen, audio and text.
        #[arg(long)]
        yes: bool,
    },
    /// Show recent calls from disk, newest first. No daemon needed.
    History {
        /// Maximum number of entries to show (default: all retained entries).
        #[arg(short = 'n', value_name = "N", default_value_t = usize::MAX, hide_default_value = true)]
        count: usize,
        /// The Wifedive instance whose history to read.
        #[arg(long, default_value = TARGET)]
        instance: String,
    },
    /// List the displays a call could see, and the one the instance grants.
    Displays,
    /// Show or change the usage statistics choice (no daemon needed for `status`).
    Analytics {
        #[command(subcommand)]
        cmd: Option<analytics::AnalyticsCmd>,
    },
    /// Draw a recorded call's message, action and memory timings as one HTML page. No daemon needed.
    Timeline {
        /// The recording directory (it holds `index.jsonl`).
        dir: std::path::PathBuf,
        /// Where to write the page (default: `timeline.html` in the recording directory).
        #[arg(long)]
        out: Option<std::path::PathBuf>,
    },
    /// Provision the bundled release for the tray. Local files only.
    #[command(hide = true)]
    SetupBundled,
}

pub async fn run(home: &Home, cmd: WifediveCmd, out: Out) -> Result<(), Failure> {
    // A call started here says so (`trigger: "cli"`), and carries this shell's statistics opt-out.
    let launch = || {
        let mut body = json!({"trigger": "cli"});
        if analytics::opted_out(|name| std::env::var(name).ok()).is_some() {
            body["analytics"] = json!(false);
        }
        body
    };
    let (message, mut body) = match &cmd {
        WifediveCmd::Start { .. } => ("start-call", launch()),
        WifediveCmd::Stop => ("end-call", json!({})),
        WifediveCmd::Say { text, .. } => ("say", {
            let mut body = launch();
            body["text"] = json!(text);
            body
        }),
        WifediveCmd::Status => ("get-status", json!({})),
        WifediveCmd::ForgetHistory { yes: false } => {
            return Err(exit::delete_confirmation_required("saved tasks, notes and conversation history").into());
        }
        WifediveCmd::ForgetHistory { yes: true } => ("forget-history", json!({"confirm":true})),
        WifediveCmd::DeleteData { yes: false } => {
            return Err(exit::delete_confirmation_required("local Wifedive data, including screen, audio and text recordings").into());
        }
        WifediveCmd::DeleteData { yes: true } => ("delete-data", json!({"confirm":true})),
        WifediveCmd::Displays => ("get-displays", json!({})),
        WifediveCmd::Analytics { cmd } => return analytics::run(home, cmd.clone(), out).await,
        WifediveCmd::History { count, instance } => return history::show(home, instance, *count, out),
        WifediveCmd::SetupBundled => return setup::run(home, out).map_err(Into::into),
        WifediveCmd::Timeline { dir, out: path } => return timeline::run(dir, path.clone(), out),
    };
    if matches!(cmd, WifediveCmd::Start { record: true } | WifediveCmd::Say { record: true, .. }) {
        body["record"] = json!(true);
    }
    let status = dispatch(home, message, body).await?;
    if out.json {
        out.value(&status);
    } else {
        println!("{}", human(&cmd, &status));
    }
    Ok(())
}

/// Sends `wifedive/<message>` with `body` to the daemon's wifedive route; its answer's body.
async fn dispatch(home: &Home, message: &str, body: Value) -> Result<Value, Failure> {
    let client = Client::connect(home, true, Need::Nothing).await.map_err(|f| {
        if f.code == exit::NO_DAEMON {
            Failure::new(exit::NO_DAEMON, format!("{}; a wifedive call runs in the daemon", f.message))
        } else {
            f
        }
    })?;
    // Deletion must target the configured instance even if another route shares its native ID.
    let target = if matches!(message, "delete-data" | "forget-history") { "wifedive/wifedive" } else { TARGET };
    let params = json!({ "target": target, "message": format!("wifedive/{message}"), "body": body });
    let result = client.call("message/dispatch", params).await;
    client.close().await;
    Ok(result.map_err(not_installed)?["response"]["body"].take())
}

/// No route matched: the instance is missing, stopped or disabled. Say where to look.
fn not_installed(e: RpcError) -> RpcError {
    if e.code != error_codes::NOT_FOUND {
        return e;
    }
    let message = format!(
        "{}: no wifedive instance is running; check it with `portos instances list` (start or enable it), or install the wifedive plugin and add an instance of it",
        e.message
    );
    RpcError { message, ..e }
}

/// One line or a few for a person; `--json` prints the status as the worker answered it.
fn human(cmd: &WifediveCmd, status: &Value) -> String {
    let state = status["callState"].as_str().unwrap_or("unknown");
    match cmd {
        WifediveCmd::Start { .. } => format!("Call started; it is {state}."),
        WifediveCmd::Say { .. } => format!("Said. The call is {state}."),
        WifediveCmd::Stop => {
            let mut lines = vec![if status["stopped"] == true { "Call ended." } else { "No call was running." }.into()];
            recording_lines(status, &mut lines);
            lines.join("\n")
        }
        WifediveCmd::Status => status_lines(status),
        WifediveCmd::ForgetHistory { .. } => "The next call will start fresh. Recordings and the call list are unchanged.".into(),
        WifediveCmd::DeleteData { .. } => {
            let removed = status["removed"].as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>();
            if removed.is_empty() { "No saved Wifedive data to delete.".into() } else { format!("Deleted {}.", removed.join(", ")) }
        }
        WifediveCmd::Displays => display_lines(status),
        WifediveCmd::Analytics { .. } | WifediveCmd::History { .. } | WifediveCmd::SetupBundled | WifediveCmd::Timeline { .. } => {
            String::new()
        }
    }
}

/// One line a display: its name, size, and whether it is the primary one, granted, or not usable.
fn display_lines(answer: &Value) -> String {
    let granted = answer["display"].as_str().unwrap_or("off");
    let list = answer["displays"].as_array().map_or(&[][..], Vec::as_slice);
    if list.is_empty() {
        return "No displays found.".to_owned();
    }
    let lines: Vec<String> = list
        .iter()
        .map(|d| {
            let id = d["id"].as_str().unwrap_or("?");
            let mut notes = Vec::new();
            if d["primary"] == true {
                notes.push("primary");
            }
            if (d["primary"] == true && granted == "primary") || granted.strip_prefix("monitor:") == Some(id) {
                notes.push("granted");
            }
            if d["available"] != true {
                notes.push("not usable in this version");
            }
            format!("{id}  {}x{}  {}", d["width"], d["height"], notes.join(", ")).trim_end().to_owned()
        })
        .collect();
    lines.join("\n")
}

fn status_lines(status: &Value) -> String {
    let mut lines = vec![format!("Call: {}", status["callState"].as_str().unwrap_or("unknown"))];
    if let Some(phase) = status["phase"].as_str() {
        lines.push(format!("Phase: {phase}"));
    }
    if let Some(reason) = status["reason"].as_str() {
        lines.push(format!("Last reason: {reason}"));
    }
    if let (Some(queue), Some(fill), Some(capacity)) =
        (status["overflow"]["queue"].as_str(), status["overflow"]["fill"].as_u64(), status["overflow"]["capacity"].as_u64())
    {
        lines.push(format!("Queue overflow: {queue} ({fill}/{capacity})"));
    }
    if let (Some(encoder), Some(capture)) = (status["media"]["encoderRestarts"].as_u64(), status["media"]["captureRestarts"].as_u64()) {
        lines.push(format!("Video restarts: {encoder} encoder, {capture} capture"));
    }
    if let Some(notice) = status["notice"].as_str() {
        lines.push(format!("Notice: {notice}"));
    }
    for flag in ["paused", "busy", "thinking"] {
        if status[flag] == true {
            lines.push(format!("{flag}: yes"));
        }
    }
    if let Some(ms) = status["timings"]["sessionCreated"].as_u64() {
        lines.push(format!("Opened after: {ms} ms"));
    }
    if let Some(sent) = status["transport"]["textsSent"].as_u64() {
        lines.push(format!("Texts sent: {sent}"));
    }
    latency_lines(&mut lines, &status["latency"]);
    response_lines(&mut lines, &status["latency"]["e2e"]);
    recording_lines(status, &mut lines);
    lines.join("\n")
}

fn latency_lines(lines: &mut Vec<String>, latency: &Value) {
    if let Some(stages) = latency["stages"].as_object().filter(|s| !s.is_empty()) {
        lines.push("Latency in µs (p50 / p90 / p99 / max)".into());
        for (stage, values) in stages {
            let [p50, p90, p99, max] = ["p50_us", "p90_us", "p99_us", "max_us"].map(|k| values[k].as_u64());
            if let (Some(p50), Some(max)) = (p50, max) {
                let label = if latency["estimates"][stage].is_string() { " (estimate)" } else { "" };
                let (p90, p99) = (p90.unwrap_or(0), p99.unwrap_or(0));
                lines.push(format!("  {stage}{label} {p50} / {p90} / {p99} / {max}"));
            }
        }
    }
    if let Some(actions) = latency["slowest"].as_array().filter(|a| !a.is_empty()) {
        lines.push("Slowest actions in µs".into());
        for a in actions {
            let kind = a["kind"].as_str().unwrap_or("unknown");
            let ticks = a["ticks_waited"].as_u64().unwrap_or(0);
            let steps = a["input_steps"].as_u64().unwrap_or(0);
            let stages = a["timings_us"].as_object().into_iter().flatten().map(|(s, us)| format!("{s}={us}")).collect::<Vec<_>>();
            lines.push(format!("  {kind} ({ticks} ticks, {steps} input steps) {}", stages.join(", ")));
        }
    }
}

fn millis(us: u64) -> String {
    format!("{}.{:03} ms", us / 1000, us % 1000)
}

fn response_lines(lines: &mut Vec<String>, summary: &Value) {
    for (source, kinds) in summary["groups"].as_object().into_iter().flatten() {
        for (kind, group) in kinds.as_object().into_iter().flatten() {
            let coverage = &group["coverage"];
            lines.push(format!("Response latency — {source} / {kind}   {} / {} measured", coverage["measured"], coverage["eligible"]));
            lines.push("  samples    p50    p90    p99    max".into());
            for (key, label) in [
                ("request_to_decision", "Request → decision"),
                ("decision_to_visible", "Decision → visible"),
                ("request_to_visible", "Request → visible"),
            ] {
                let v = &group[key];
                if let (Some(p50), Some(max)) = (v["p50_us"].as_u64(), v["max_us"].as_u64()) {
                    let [p90, p99] = ["p90_us", "p99_us"].map(|k| millis(v[k].as_u64().unwrap_or(0)));
                    lines.push(format!("  {label}    {}    {}    {p90}    {p99}    {}", v["count"], millis(p50), millis(max)));
                }
            }
        }
    }
    let last = &summary["last"];
    if let Some(kind) = last["kind"].as_str() {
        lines.push(format!("Last action: {kind}"));
        for (key, label) in [
            ("decision_to_input_us", "Decision → input"),
            ("input_to_visible_us", "Input → visible"),
            ("command_offset_us", "Command offset"),
        ] {
            if let Some(us) = last[key].as_u64() {
                lines.push(format!("  {label}    {}", millis(us)));
            }
        }
        for (key, label) in [("visual_quality", "Visual evidence"), ("speech_quality", "Speech endpoint"), ("reason", "Unavailable")] {
            if let Some(v) = last[key].as_str() {
                lines.push(format!("  {label}    {}", v.replace('_', " ")));
            }
        }
    }
    if let Some(reasons) = summary["unmeasured"].as_object().filter(|m| !m.is_empty()) {
        let items = reasons.iter().map(|(reason, count)| format!("{count} {}", reason.replace('_', " "))).collect::<Vec<_>>();
        lines.push(format!("Unmeasured: {}", items.join(", ")));
    }
    if let Some(n) = summary["dropped_observations"].as_u64().filter(|&n| n > 0) {
        lines.push(format!("Dropped observations: {n}"));
    }
}

fn recording_lines(status: &Value, lines: &mut Vec<String>) {
    let rec = &status["recording"];
    if let Some(path) = rec["path"].as_str() {
        lines.push(format!("Recording: {path}"));
        match rec["notice"]["reason"].as_str() {
            Some("SKYDIVE_RECORDING_SIZE_LIMIT") => lines.push("Recording reached its 2 GiB size limit.".into()),
            Some("SKYDIVE_RECORDING_WRITE_FAILED") => lines.push("Recording stopped because a file could not be written.".into()),
            _ => {}
        }
        if let Some(n) = rec["dropped"].as_u64().filter(|n| *n > 0) {
            lines.push(format!("Recording entries dropped: {n}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn response_latency_shows_coverage_and_only_measured_stages() {
        let status = json!({"latency":{"e2e":{"groups":{"voice":{"scroll":{"coverage":{"measured":1,"eligible":2},
            "request_to_visible":{"count":1,"p50_us":133_333,"p90_us":140_000,"p95_us":150_000,"p99_us":160_000,"max_us":170_001}}}},
            "last":{"kind":"scroll","speech_quality":"vad_estimate"},"unmeasured":{"no_visual_change":1}},
            "stages":{"ice_rtt":{"count":3,"p50_us":4_000,"p90_us":5_000,"p95_us":5_000,"p99_us":6_000,"max_us":7_000}}}});
        let human = status_lines(&status);
        for part in ["voice / scroll", "1 / 2 measured", "133.333 ms", "vad estimate", "1 no visual change"] {
            assert!(human.contains(part));
        }
        assert!(human.contains("133.333 ms    140.000 ms    160.000 ms    170.001 ms"), "p50, p90, p99 and max: {human}");
        assert!(human.contains("(p50 / p90 / p99 / max)") && human.contains("ice_rtt 4000 / 5000 / 6000 / 7000"), "{human}");
        assert!(!human.contains("Decision → visible"));
    }

    #[test]
    fn people_get_short_lines() {
        let open = json!({"callState": "open", "reason": null, "paused": false, "busy": false});
        assert_eq!(human(&WifediveCmd::Start { record: false }, &json!({"callState": "connecting"})), "Call started; it is connecting.");
        assert_eq!(human(&WifediveCmd::Say { text: "hi".into(), record: false }, &open), "Said. The call is open.");
        assert_eq!(human(&WifediveCmd::Stop, &json!({"callState": "idle", "stopped": true})), "Call ended.");
        assert_eq!(human(&WifediveCmd::Stop, &json!({"callState": "idle", "stopped": false})), "No call was running.");
        assert_eq!(status_lines(&json!({"callState": "open", "thinking": true})), "Call: open\nthinking: yes");
        let status = json!({"callState": "idle", "phase": "closed", "reason": "user_stop", "paused": false, "busy": true,
            "timings": {"sessionCreated": 812}, "transport": {"textsSent": 1}});
        assert_eq!(
            human(&WifediveCmd::Status, &status),
            "Call: idle\nPhase: closed\nLast reason: user_stop\nbusy: yes\nOpened after: 812 ms\nTexts sent: 1"
        );
        let fresh = json!({"callState": "open", "reason": null, "notice": "SKYDIVE_STORE_UNREADABLE"});
        assert_eq!(human(&WifediveCmd::Status, &fresh), "Call: open\nNotice: SKYDIVE_STORE_UNREADABLE");
    }

    #[test]
    fn each_display_is_a_line() {
        let answer = json!({"display": "primary", "displays": [
            {"id": r"\\.\DISPLAY1", "primary": true, "available": true, "width": 2560, "height": 1440},
            {"id": r"\\.\DISPLAY2", "primary": false, "available": false, "width": 1920, "height": 1080},
        ]});
        assert_eq!(
            human(&WifediveCmd::Displays, &answer),
            "\\\\.\\DISPLAY1  2560x1440  primary, granted\n\\\\.\\DISPLAY2  1920x1080  not usable in this version"
        );
        assert_eq!(human(&WifediveCmd::Displays, &json!({"display": "off", "displays": []})), "No displays found.");
    }

    #[test]
    fn a_missing_route_says_what_to_install() {
        let e = not_installed(RpcError::new(error_codes::NOT_FOUND, "no device or route matches \"wifedive\""));
        assert!(e.message.contains("portos instances list") && e.message.contains("install the wifedive plugin"), "{}", e.message);
        assert_eq!(Failure::from(e).code, exit::TARGET);
        let other = not_installed(RpcError::new(error_codes::CONFLICT, "busy"));
        assert_eq!(other.message, "busy");
    }
}
