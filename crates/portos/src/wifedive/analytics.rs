//! `portos wifedive analytics [status | on | off | record <EVENT>]`: Wifedive's usage statistics
//! (Wifedive CX §3.1 step 6, Skydive Windows plan §9.4). The choice is the `wifedive` instance's
//! `analytics` setting, on unless turned off; `DO_NOT_TRACK` or `WIFEDIVE_NO_ANALYTICS` set to
//! anything but `0` turns statistics off whatever the setting says, and so does the installer's
//! `ANALYTICS=0` until they are turned on here or in Settings.
//!
//! The worker sends them (W21, `portos-skydive/src/analytics`); its environment is cleared, so
//! the daemon writes the opt-out it found in its own into the instance's data directory as it
//! starts ([`store_opt_out`]). The files there are W21's; keep the names and shapes in step with
//! `portos-skydive/src/analytics/files.rs`.

use std::path::PathBuf;

use portos_config::Home;
use portos_jsonrpc::{RpcError, error_codes};
use serde_json::{Map, Value, json};

use crate::client::{Client, Need};
use crate::exit::Failure;
use crate::output::Out;

/// The instance the setting is on: the Wifedive plugin's one, by its usual ID.
const INSTANCE: &str = "wifedive";
/// The setting.
const KEY: &str = "analytics";
/// Each turns statistics off when set to anything but `0` or empty, checked in this order.
pub const OPT_OUTS: [&str; 2] = ["DO_NOT_TRACK", "WIFEDIVE_NO_ANALYTICS"];
/// The installer's `ANALYTICS=0`, as `offBy` names it.
const INSTALLER: &str = "ANALYTICS=0";
/// In the home's state directory: the installer was given `ANALYTICS=0` (written by `portos-tray
/// --analytics off`; removed by `on`).
pub const INSTALLER_MARKER: &str = "wifedive-analytics-off";
/// W21's files in the instance's data directory.
const ID_FILE: &str = "analytics-id.json";
const SENT_FILE: &str = "analytics-sent.jsonl";
const OPT_OUT_FILE: &str = "analytics-opt-out.json";
const SENDER_FILE: &str = "analytics-sender.json";

#[derive(clap::Subcommand, Clone)]
pub enum AnalyticsCmd {
    /// Show whether usage statistics are on, what turned them off, the stored client id and the
    /// last events sent (the default).
    Status,
    /// Turn usage statistics on (the default).
    On,
    /// Turn usage statistics off; the stored client id is deleted.
    Off,
    /// Record one event (the tray's install and update pings, setup steps, error cards and menu
    /// items), a JSON object such as `{"event":"wd_feature","name":"screen"}`.
    Record {
        /// The event, as JSON.
        event: String,
    },
}

pub async fn run(home: &Home, cmd: Option<AnalyticsCmd>, out: Out) -> Result<(), Failure> {
    let env = |name: &str| std::env::var(name).ok();
    let on = match cmd {
        Some(AnalyticsCmd::Record { event }) => return record(home, &event, opted_out(env), out).await,
        Some(AnalyticsCmd::On) => Some(true),
        Some(AnalyticsCmd::Off) => Some(false),
        Some(AnalyticsCmd::Status) | None => None,
    };
    let mut config = instance_config(home)?;
    if let Some(on) = on {
        Files::of(home).choose(on);
        config.insert(KEY.into(), Value::Bool(on));
        let client = Client::connect(home, false, Need::Nothing).await?;
        let result = client.call("instances/update", json!({"instance": INSTANCE, "config": config})).await;
        client.close().await;
        result?;
    }
    let status = status(&config, env, &Files::of(home));
    if out.json {
        out.value(&status);
    } else {
        println!("{}", human(&status));
    }
    Ok(())
}

/// `record`: dropped here when this shell opted out, else sent to the worker (`wifedive/record`).
async fn record(home: &Home, event: &str, off_by: Option<&'static str>, out: Out) -> Result<(), Failure> {
    let event: Value = serde_json::from_str(event).map_err(|e| {
        RpcError::new(error_codes::INVALID_PARAMS, format!("the event is not JSON: {e}"))
            .with_data("type", json!("INVALID_PARAMS"))
            .with_data("reason", json!("ANALYTICS_EVENT_INVALID"))
    })?;
    let answer = match off_by {
        Some(var) => json!({"recorded": false, "offBy": var}),
        None => super::dispatch(home, "record", event).await?,
    };
    if out.json {
        out.value(&answer);
    } else if answer["recorded"] == true {
        println!("Recorded.");
    } else {
        println!("Not recorded: usage statistics are off.");
    }
    Ok(())
}

/// The variable that opts this process out, if one does.
pub fn opted_out(env: impl Fn(&str) -> Option<String>) -> Option<&'static str> {
    OPT_OUTS.into_iter().find(|name| env(name).is_some_and(|v| !v.is_empty() && v != "0"))
}

/// The daemon, as it starts: writes the opt-out of its environment (or the installer's) where the
/// worker reads it, or removes a stale one. The worker's environment is cleared, so this is how
/// `DO_NOT_TRACK` and `WIFEDIVE_NO_ANALYTICS` reach it.
pub fn store_opt_out(home: &Home) {
    Files::of(home).store_opt_out(|name| std::env::var(name).ok());
}

impl Files {
    fn store_opt_out(&self, env: impl Fn(&str) -> Option<String>) {
        let files = self;
        let off_by = opted_out(env).or_else(|| files.installer().then_some(INSTALLER));
        let Some(var) = off_by else { return files.remove(OPT_OUT_FILE) };
        let written = std::fs::create_dir_all(&files.dir)
            .and_then(|()| std::fs::write(files.dir.join(OPT_OUT_FILE), json!({"offBy": var}).to_string()));
        if let Err(e) = written {
            tracing::warn!("wifedive usage statistics: the opt-out could not be stored for the worker: {e}");
        }
    }

    /// `on` or `off`, before the instance restarts: `on` forgets the installer's choice; `off`
    /// deletes the stored id first, so a request the worker sends at exit finds none and is
    /// dropped.
    fn choose(&self, on: bool) {
        if on {
            self.forget_installer();
        } else {
            self.remove(ID_FILE);
        }
    }
}

/// W21's files of the `wifedive` instance, and the installer's marker.
struct Files {
    dir: PathBuf,
    marker: PathBuf,
}

impl Files {
    fn of(home: &Home) -> Self {
        Self { dir: home.instance_data_dir(INSTANCE), marker: home.state_dir().join(INSTALLER_MARKER) }
    }

    fn remove(&self, name: &str) {
        let _ = std::fs::remove_file(self.dir.join(name));
    }

    fn installer(&self) -> bool {
        self.marker.is_file()
    }

    /// `on`: the installer's choice no longer holds; its opt-out, if the daemon wrote it, goes too.
    fn forget_installer(&self) {
        let _ = std::fs::remove_file(&self.marker);
        if self.stored_opt_out().as_deref() == Some(INSTALLER) {
            self.remove(OPT_OUT_FILE);
        }
    }

    fn read(&self, name: &str) -> Option<Value> {
        serde_json::from_str(&std::fs::read_to_string(self.dir.join(name)).ok()?).ok()
    }

    fn stored_opt_out(&self) -> Option<String> {
        self.read(OPT_OUT_FILE)?["offBy"].as_str().map(str::to_owned)
    }

    fn client_id(&self) -> Option<String> {
        self.read(ID_FILE)?["client_id"].as_str().map(str::to_owned)
    }

    /// Whether the worker's build sends at all, as it noted at its last start (`None` before any).
    fn sender(&self) -> Option<bool> {
        self.read(SENDER_FILE)?["sender"].as_bool()
    }

    fn sent(&self) -> Vec<Value> {
        let text = std::fs::read_to_string(self.dir.join(SENT_FILE)).unwrap_or_default();
        text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
    }
}

/// `{analytics, enabled, offBy, sender, clientId, sent}`: the stored choice, whether the choice and
/// the opt-outs allow statistics, what turned them off (`null` when nothing did), whether the worker's build has a sender
/// at all (`false` in a build from source without the ids, `null` before the instance has
/// started), the stored `client_id` (`null` when none is), and the last events sent, oldest
/// first, each `{time, client_id, delivered, event}`.
fn status(config: &Map<String, Value>, env: impl Fn(&str) -> Option<String>, files: &Files) -> Value {
    let choice = config.get(KEY).and_then(Value::as_bool).unwrap_or(true);
    let off_by: Option<String> =
        opted_out(env).map(str::to_owned).or_else(|| files.stored_opt_out()).or_else(|| files.installer().then(|| INSTALLER.to_owned()));
    let sender = files.sender();
    json!({
        "analytics": choice,
        "enabled": choice && off_by.is_none(),
        "offBy": off_by,
        "sender": sender,
        "clientId": files.client_id(),
        "sent": files.sent(),
    })
}

fn human(status: &Value) -> String {
    let mut lines = vec![match (status["enabled"] == true, status["offBy"].as_str()) {
        _ if status["sender"] == false => "This build has no usage statistics sender: nothing is sent.".to_owned(),
        (true, _) => "Usage statistics are on.".to_owned(),
        (false, Some(var)) => format!("Usage statistics are off: {var} is set."),
        (false, None) => "Usage statistics are off.".to_owned(),
    }];
    if let Some(id) = status["clientId"].as_str() {
        lines.push(format!("Client id: {id}"));
    }
    let sent = status["sent"].as_array().map_or(&[][..], Vec::as_slice);
    if !sent.is_empty() {
        lines.push(format!("The last {} events sent:", sent.len()));
        lines.extend(sent.iter().map(|l| format!("  {}", l["event"])));
    }
    lines.join("\n")
}

/// The `wifedive` instance's `[config]`; none is `NOT_FOUND` (exit 7).
fn instance_config(home: &Home) -> Result<Map<String, Value>, Failure> {
    let file = home.instances_dir().join(format!("{INSTANCE}.toml"));
    let missing = || {
        RpcError::new(
            error_codes::NOT_FOUND,
            format!("no {INSTANCE} instance: install the wifedive plugin and add an instance of it ({} is missing)", file.display()),
        )
    };
    let text = std::fs::read_to_string(&file).map_err(|_| missing())?;
    let table: toml::Table =
        toml::from_str(&text).map_err(|e| RpcError::new(error_codes::INVALID_CONFIG, format!("{}: {e}", file.display())))?;
    match table.get("config").map(serde_json::to_value) {
        None => Ok(Map::new()),
        Some(Ok(Value::Object(m))) => Ok(m),
        Some(_) => Err(RpcError::new(error_codes::INVALID_CONFIG, format!("{}: [config] is not a table", file.display())).into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |name| pairs.iter().find(|(n, _)| *n == name).map(|(_, v)| (*v).to_owned())
    }

    fn files(dir: &std::path::Path) -> Files {
        Files { dir: dir.join("data"), marker: dir.join("state").join(INSTALLER_MARKER) }
    }

    #[test]
    fn on_by_default_off_when_turned_off_or_opted_out() {
        let dir = tempfile::tempdir().unwrap();
        let f = files(dir.path());
        let none = Map::new();
        assert_eq!(
            status(&none, env(&[]), &f),
            json!({"analytics": true, "enabled": true, "offBy": null, "sender": null, "clientId": null, "sent": []})
        );
        let off: Map<String, Value> = [(KEY.to_owned(), json!(false))].into_iter().collect();
        assert_eq!(status(&off, env(&[]), &f)["enabled"], false);
        assert_eq!(status(&none, env(&[("DO_NOT_TRACK", "1")]), &f)["offBy"], "DO_NOT_TRACK");
        assert_eq!(status(&none, env(&[("WIFEDIVE_NO_ANALYTICS", "yes")]), &f)["enabled"], false);
        assert_eq!(status(&none, env(&[("DO_NOT_TRACK", "0"), ("WIFEDIVE_NO_ANALYTICS", "")]), &f)["enabled"], true, "0 and empty do not");
        assert_eq!(human(&status(&none, env(&[("DO_NOT_TRACK", "1")]), &f)), "Usage statistics are off: DO_NOT_TRACK is set.");
        assert_eq!(human(&status(&off, env(&[]), &f)), "Usage statistics are off.");
        assert_eq!(human(&status(&none, env(&[]), &f)), "Usage statistics are on.");
    }

    #[test]
    fn the_daemons_opt_out_the_installers_and_what_was_sent_show_in_status() {
        let dir = tempfile::tempdir().unwrap();
        let f = files(dir.path());
        std::fs::create_dir_all(&f.dir).unwrap();
        std::fs::write(f.dir.join(OPT_OUT_FILE), r#"{"offBy":"WIFEDIVE_NO_ANALYTICS"}"#).unwrap();
        assert_eq!(status(&Map::new(), env(&[]), &f)["offBy"], "WIFEDIVE_NO_ANALYTICS", "the daemon's environment counts");
        std::fs::remove_file(f.dir.join(OPT_OUT_FILE)).unwrap();
        std::fs::create_dir_all(f.marker.parent().unwrap()).unwrap();
        std::fs::write(&f.marker, "").unwrap();
        assert_eq!(status(&Map::new(), env(&[]), &f)["offBy"], INSTALLER);
        f.forget_installer();
        assert_eq!(status(&Map::new(), env(&[]), &f)["offBy"], Value::Null, "on undoes the installer's choice");
        std::fs::write(f.dir.join(ID_FILE), r#"{"client_id":"0f0f0f0f-0000-4000-8000-000000000000"}"#).unwrap();
        let line = json!({"time": 1, "client_id": "0f0f0f0f-0000-4000-8000-000000000000", "delivered": true, "event": {"name": "wd_feature", "params": {"name": "screen"}}});
        std::fs::write(f.dir.join(SENT_FILE), format!("{line}\n")).unwrap();
        let s = status(&Map::new(), env(&[]), &f);
        assert_eq!((&s["clientId"], &s["sent"]), (&json!("0f0f0f0f-0000-4000-8000-000000000000"), &json!([line])));
        assert_eq!(
            human(&s),
            "Usage statistics are on.\nClient id: 0f0f0f0f-0000-4000-8000-000000000000\nThe last 1 events sent:\n  {\"name\":\"wd_feature\",\"params\":{\"name\":\"screen\"}}"
        );
    }

    #[test]
    fn the_daemon_hands_its_opt_out_and_the_installers_to_the_worker() {
        let dir = tempfile::tempdir().unwrap();
        let f = files(dir.path());
        let stored = |f: &Files| f.stored_opt_out();
        f.store_opt_out(env(&[]));
        assert_eq!(stored(&f), None, "nothing set: nothing stored");
        f.store_opt_out(env(&[("DO_NOT_TRACK", "1")]));
        assert_eq!(stored(&f).as_deref(), Some("DO_NOT_TRACK"));
        f.store_opt_out(env(&[("WIFEDIVE_NO_ANALYTICS", "yes")]));
        assert_eq!(stored(&f).as_deref(), Some("WIFEDIVE_NO_ANALYTICS"));
        f.store_opt_out(env(&[("DO_NOT_TRACK", "0")]));
        assert_eq!(stored(&f), None, "a stale opt-out is removed; 0 does not opt out");
        std::fs::create_dir_all(f.marker.parent().unwrap()).unwrap();
        std::fs::write(&f.marker, "").unwrap();
        f.store_opt_out(env(&[]));
        assert_eq!(stored(&f).as_deref(), Some(INSTALLER), "the installer's ANALYTICS=0");
        f.choose(true);
        assert_eq!((stored(&f), f.installer()), (None, false), "on forgets the installer's choice");
    }

    #[test]
    fn off_deletes_the_id_before_the_restart_and_a_build_without_a_sender_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let f = files(dir.path());
        std::fs::create_dir_all(&f.dir).unwrap();
        std::fs::write(f.dir.join(ID_FILE), r#"{"client_id":"0f0f0f0f-0000-4000-8000-000000000000"}"#).unwrap();
        f.choose(false);
        assert_eq!(f.client_id(), None, "off deletes the stored id");
        std::fs::write(f.dir.join(SENDER_FILE), r#"{"sender":false}"#).unwrap();
        let s = status(&Map::new(), env(&[]), &f);
        assert_eq!((&s["enabled"], &s["sender"]), (&json!(true), &json!(false)), "the choice allows it; the build has no sender");
        assert_eq!(human(&s), "This build has no usage statistics sender: nothing is sent.");
    }
}
