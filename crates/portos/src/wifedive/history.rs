use portos_config::Home;
use serde_json::Value;

use crate::exit::{self, Failure};
use crate::output::Out;

pub(super) fn show(home: &Home, instance: &str, count: usize, out: Out) -> Result<(), Failure> {
    portos_domain::validate_name("instance", instance).map_err(|_| exit::invalid_history_instance())?;
    let calls = portos_runtime::recent_wifedive_calls(home, instance, count)?;
    if out.json {
        out.value(&Value::Array(calls));
    } else if calls.is_empty() {
        println!("No Wifedive call history.");
    } else {
        for call in &calls {
            println!("{}", summary(call));
        }
    }
    Ok(())
}

fn summary(call: &Value) -> String {
    let time = call["startedAt"].as_str().or_else(|| call["endedAt"].as_str()).unwrap_or("unknown time");
    let reason = call["reason"].as_str().unwrap_or("unknown reason");
    let duration = call["durationMs"].as_u64().map_or_default(|ms| format!("  {ms} ms"));
    let exit = call["exitCode"]
        .as_i64()
        .map_or_else(|| call["signal"].as_i64().map_or_default(|sig| format!("  signal {sig}")), |code| format!("  exit {code}"));
    format!("{time}  {reason}{duration}{exit}")
}
