//! Only the host owns the shared Port OS logs. After the worker confirms deletion,
//! remove this instance's lines under the log writer's rotation lock, still in the
//! route's dispatch lane. The worker never needs access outside its data directory.

use std::fs::{self, File};
use std::io;
use std::path::Path;

use portos_config::Home;
use portos_domain::Route;
use portos_domain::protocol::{DispatchResult, Outcome};
use portos_jsonrpc::{RpcError, error_codes};
use serde_json::json;

pub(super) async fn finish(home: &Home, route: &Route, result: Result<DispatchResult, RpcError>) -> Result<DispatchResult, RpcError> {
    let mut result = result?;
    if result.outcome != Outcome::Completed {
        return Ok(result);
    }
    let removed = result.response.as_mut().and_then(|r| r.body["removed"].as_array_mut()).ok_or_else(incomplete)?;
    let (dir, instance, route) = (home.logs_dir(), route.instance_id.clone(), route.local_route_id.clone());
    let cleaned = tokio::task::spawn_blocking(move || clean(&dir, &instance, &route)).await;
    match cleaned {
        Ok(Ok(true)) => removed.push(json!("Wifedive log entries")),
        Ok(Ok(false)) => {}
        _ => return Err(incomplete()),
    }
    Ok(result)
}

fn incomplete() -> RpcError {
    RpcError::new(error_codes::OUTCOME_UNKNOWN, "Local data may have been deleted, but log cleanup could not be confirmed.")
        .with_data("reason", json!("SKYDIVE_DELETE_INCOMPLETE"))
}

fn clean(dir: &Path, instance: &str, route: &str) -> io::Result<bool> {
    if !dir.try_exists()? {
        return Ok(false);
    }
    let mut changed = false;
    for stem in ["daemon", "app-server"] {
        let path = dir.join(format!("{stem}.log"));
        let lock = File::options().create(true).truncate(false).write(true).open(path.with_extension("log.lock"))?;
        lock.lock()?;
        for ext in ["log", "1.log", "2.log", "log.tmp", "1.log.tmp", "2.log.tmp"] {
            changed |= filter(&path.with_extension(ext), instance, route)?;
        }
    }
    Ok(changed)
}

fn filter(path: &Path, instance: &str, route: &str) -> io::Result<bool> {
    let bytes = match fs::read(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        other => other?,
    };
    let mut kept = Vec::new();
    for line in bytes.split_inclusive(|b| *b == b'\n') {
        let text = crate::logs::strip_ansi(&String::from_utf8_lossy(line));
        // The host appends its fields after the worker's message. Prefer that last
        // attribution even if some other worker mentioned this instance in its text.
        let ours = text.split_ascii_whitespace().rev().find_map(|field| {
            field
                .strip_prefix("instance=")
                .map(|v| v.trim_matches('"') == instance)
                .or_else(|| field.strip_prefix("route=").map(|v| v.trim_matches('"') == route))
        });
        let droid = instance == "wifedive" && droid_diagnostic(&text);
        if ours != Some(true) && !droid {
            kept.extend_from_slice(line);
        }
    }
    if kept.len() == bytes.len() {
        return Ok(false);
    }
    portos_config::atomic_write(path, &kept)?;
    Ok(true)
}

// The droid's call link uses the default Wifedive route. Require both the
// host's final attribution and the producer prefix, never a mention in prose.
fn droid_diagnostic(text: &str) -> bool {
    let Some(message) = text.trim_end().strip_suffix(" instance=agent") else { return false };
    let Some((_, detail)) = message.split_once("INFO agent: ") else { return false };
    if detail.starts_with("[wifedive] ") {
        return true;
    }
    // Existing logs from before the tag was added.
    let Some(command) = detail.strip_prefix("wifedive ") else { return false };
    matches!(command.split_once(' '), Some(("start-call" | "say" | "end-call" | "get-status", rest))
        if rest.starts_with("failed: ") || rest == "ended quietly: the computer went to sleep")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn droid_call_diagnostics_are_removed_only_with_the_default_instance() {
        let th = portos_testkit::TestHome::new();
        let dir = th.home.logs_dir();
        let kept = "INFO agent: unrelated instance=agent\nINFO agent: mentioned [wifedive] instance=agent\n\
                    INFO agent: [wifedive] start-call failed instance=other\nINFO agent: wifedive settings saved instance=agent\n";
        let calls = "2026-12-17T01:00:00Z  INFO agent: [wifedive] start-call failed instance=agent\n\
                     2026-12-17T01:00:01Z  INFO agent: [wifedive] say ended quietly: the computer went to sleep instance=agent\r\n\
                     INFO agent: wifedive end-call failed: unavailable instance=agent\n";
        for name in ["daemon.log", "app-server.log"] {
            let path = dir.join(name);
            fs::write(&path, format!("{calls}{kept}")).unwrap();
            assert!(!clean(&dir, "other-wifedive", "other-wifedive/wifedive").unwrap());
            assert!(clean(&dir, "wifedive", "wifedive/wifedive").unwrap());
            assert_eq!(fs::read_to_string(path).unwrap(), kept);
        }
    }

    #[test]
    fn deletion_preserves_other_instances_and_unrelated_logs() {
        let th = portos_testkit::TestHome::new();
        let dir = th.home.logs_dir();
        let other = b"INFO worker instance=wifedive-2\r\nINFO unrelated\nINFO mentions instance=wifedive instance=agent\n";
        for name in [
            "daemon.log",
            "app-server.1.log",
            "daemon.2.log",
            "app-server.log.tmp",
            "daemon.1.log.tmp",
            "daemon.2.log.tmp",
            "app-server.1.log.tmp",
            "app-server.2.log.tmp",
        ] {
            let path = dir.join(name);
            let ours = b"INFO portos::worker: ended \x1b[2minstance\x1b[0m=wifedive\nINFO dispatch route=wifedive/wifedive\n";
            fs::write(&path, [other.as_slice(), ours.as_slice()].concat()).unwrap();
            assert!(clean(&dir, "wifedive", "wifedive/wifedive").unwrap());
            assert_eq!(fs::read(path).unwrap(), other);
        }
        assert!(!clean(&dir, "wifedive", "wifedive/wifedive").unwrap());
    }
}
