//! Local, window-scoped agent channel. All messages go through the plugin's ordinary engine.
use super::Failure;
use portos_computer_use::{Engine, Settings, native_macos::MacBackend};
use serde_json::{Value, json};
use std::io::{self, BufRead, Write};

pub fn run(apps: &[String]) -> Result<(), Failure> {
    if apps.iter().any(|s| s.is_empty() || s == "*") {
        return Err(Failure::usage("name each allowed bundle ID explicitly"));
    }
    let engine = Engine::new(MacBackend, Settings::from_config(&json!({"allowed_apps":apps})).map_err(Failure)?);
    let runtime = tokio::runtime::Builder::new_current_thread().enable_time().build().map_err(super::io_failure)?;
    let mut output = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let request: Value =
            serde_json::from_str(&line.map_err(super::io_failure)?).map_err(|_| Failure::usage("expected one JSON object per line"))?;
        let method = request["method"].as_str().unwrap_or_default();
        let result = if method == "status" {
            Ok(Value::Object(engine.attributes()))
        } else {
            runtime.block_on(engine.computer_use(method, &request["params"]))
        };
        let mut response = match result {
            Ok(v) => json!({"result":v}),
            Err(e) => json!({"error":e}),
        };
        response["id"] = request["id"].clone();
        response["jsonrpc"] = "2.0".into();
        writeln!(output, "{response}").and_then(|()| output.flush()).map_err(super::io_failure)?;
    }
    Ok(())
}
