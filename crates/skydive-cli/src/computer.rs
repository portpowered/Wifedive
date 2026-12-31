//! Local, window-scoped agent channel. All messages go through the plugin's ordinary engine.
use super::Failure;
use portos_computer_use::{Engine, Settings, native_macos::MacBackend};
use serde_json::{Value, json};
use std::io::{self, BufRead, Write};
use std::sync::Arc;

pub fn run(apps: &[String]) -> Result<(), Failure> {
    if apps.iter().any(|s| s.is_empty() || s == "*") {
        return Err(Failure::usage("name each allowed bundle ID explicitly"));
    }
    let engine = Arc::new(Engine::new(MacBackend::default(), Settings::from_config(&json!({"allowed_apps":apps})).map_err(Failure)?));
    // Its worker also runs the engine's timers, which let go of held input
    // and end sessions while this thread waits for a line.
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_time().build().map_err(super::io_failure)?;
    // Messages are answered in order, except the ones that stop others.
    let (queue, mut waiting) = tokio::sync::mpsc::unbounded_channel::<Value>();
    let ordered = {
        let engine = Arc::clone(&engine);
        runtime.spawn(async move {
            while let Some(request) = waiting.recv().await {
                answer(&engine, &request).await?;
            }
            io::Result::Ok(())
        })
    };
    let mut stops = Vec::new();
    for line in io::stdin().lock().lines() {
        let request: Value =
            serde_json::from_str(&line.map_err(super::io_failure)?).map_err(|_| Failure::usage("expected one JSON object per line"))?;
        if matches!(request["method"].as_str(), Some("stop-actions" | "end-session")) {
            let engine = Arc::clone(&engine);
            stops.push(runtime.spawn(async move { answer(&engine, &request).await }));
        } else if queue.send(request).is_err() {
            break; // Nobody reads the answers any more.
        }
    }
    drop(queue);
    stops.push(ordered);
    for task in stops {
        runtime.block_on(task).map_err(io::Error::other).flatten().map_err(super::io_failure)?;
    }
    Ok(())
}

async fn answer(engine: &Engine<MacBackend>, request: &Value) -> io::Result<()> {
    let method = request["method"].as_str().unwrap_or_default();
    let result =
        if method == "status" { Ok(Value::Object(engine.attributes())) } else { engine.computer_use(method, &request["params"]).await };
    let mut response = match result {
        Ok(v) => json!({"result":v}),
        Err(e) => json!({"error":e}),
    };
    response["id"] = request["id"].clone();
    response["jsonrpc"] = "2.0".into();
    let mut output = io::stdout().lock();
    writeln!(output, "{response}").and_then(|()| output.flush())
}
