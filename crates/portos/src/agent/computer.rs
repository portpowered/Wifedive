//! Explicit app grants for local MCP clients, including the droid.
use super::{Client, Failure, Home, Need, Out, Value, json};
use portos_config::{ComputerAccessError as Error, computer_instance, load_config, load_snapshot, set_computer_access};
use portos_jsonrpc::{RpcError, error_codes as codes};

fn failure(error: Error) -> RpcError {
    let (code, reason) = match error {
        Error::InvalidApps => (codes::INVALID_PARAMS, "COMPUTER_APP_INVALID"),
        Error::Disabled => (codes::DENIED, "DESKTOP_DISABLED"),
        Error::MissingBundle => (codes::UNAVAILABLE, "COMPUTER_PLUGIN_MISSING"),
        Error::Conflict => (codes::CONFLICT, "COMPUTER_ACCESS_CONFLICT"),
        Error::InvalidConfig => (codes::INVALID_CONFIG, "COMPUTER_ACCESS_CONFIG"),
        Error::Write | Error::InUse => (codes::UNAVAILABLE, "COMPUTER_ACCESS_WRITE"),
        Error::Restore => (codes::OUTCOME_UNKNOWN, "OUTCOME_UNKNOWN"),
    };
    let mut rpc = RpcError::new(code, error.to_string()).with_data("reason", json!(reason));
    if code == codes::INVALID_PARAMS {
        rpc = rpc.with_data("type", json!("INVALID_PARAMS"));
    }
    rpc
}

fn unconfirmed() -> RpcError {
    RpcError::new(
        codes::OUTCOME_UNKNOWN,
        "The files were saved but the daemon did not confirm the change. Check its status before continuing.",
    )
    .with_data("reason", json!("OUTCOME_UNKNOWN"))
}

pub(super) async fn run(home: &Home, ne: bool, apps: Vec<String>, off: bool, out: Out) -> Result<(), Failure> {
    // Windows reports stable executable IDs in lowercase. Preserve bundle
    // and application identifiers on case-sensitive backends.
    let apps: Vec<_> = apps.into_iter().map(|id| if cfg!(windows) { id.to_ascii_lowercase() } else { id }).collect();
    let change = off || !apps.is_empty();
    let client = if change {
        // Establish ownership before editing. A read-only status query never
        // starts a temporary runtime or installs a plugin.
        Some(Client::connect(home, ne, Need::Nothing).await?)
    } else {
        Client::connect_daemon(home).await?
    };
    let daemon = client.as_ref().filter(|c| c.is_daemon());
    let result = async {
        if change {
            set_computer_access(home, &apps).map_err(failure)?;
            if let Some(client) = daemon
                && let Err(error) = client.call("config/apply", Value::Null).await
                && !(off && error.code == codes::INVALID_CONFIG)
            {
                return Err(unconfirmed());
            }
        }
        // A failed snapshot can still close the MCP gate. Confirm the live
        // result before reporting a successful revocation to the user.
        let state = status(home, daemon).await.map_err(|e| if change { unconfirmed() } else { e })?;
        if change && (state["mcpEnabled"] == off || state["savedMcpEnabled"] == off || (!off && state["allowedApps"] != json!(apps))) {
            return Err(unconfirmed());
        }
        Ok(state)
    }
    .await;
    if let Some(client) = client {
        client.close().await;
    }
    let state = result?;
    if out.json {
        out.value(&state);
    } else {
        println!("Desktop master switch: {}", if state["desktopEnabled"] == true { "on" } else { "off" });
        println!("Computer access for all local MCP clients: {}", if state["mcpEnabled"] == true { "on" } else { "off" });
        if let Some(id) = state["mcpInstance"].as_str() {
            println!("Restricted to computer-use instance {id}");
        }
        println!("Allowed apps: {}", state["allowedApps"]);
        if let Some(problem) = state["problem"].as_str() {
            println!("{problem}");
        } else if state["enabled"] == true {
            match state["ready"].as_bool() {
                Some(true) => println!("Native screen capture and input are ready."),
                Some(false) => println!("Check the computer-use worker and screen capture and input permissions."),
                None => println!("Start the daemon to check native permissions."),
            }
        }
    }
    Ok(())
}

fn saved_status(home: &Home) -> Result<Value, RpcError> {
    let config = load_config(home).map_err(|_| failure(Error::InvalidConfig))?;
    let mut state = json!({
        "platform":std::env::consts::OS,
        "desktopEnabled":config.desktop.enabled, "mcpEnabled":config.mcp.allow_computer_use,
        "savedMcpEnabled":config.mcp.allow_computer_use, "mcpInstance":config.mcp.computer_use_instance,
        "bundled":portos_config::bundled_plugin("computer-use").is_some(),
        "instance":null, "allowedApps":[], "enabled":false,
        "ready":null, "capturePermission":null, "inputPermission":null,
    });
    // Leave the off switch available even for a profile with a broken instance.
    let snapshot = load_snapshot(home);
    let instance = match snapshot.as_ref().map_err(|_| Error::InvalidConfig).and_then(computer_instance) {
        Ok(Some(i)) => i,
        Ok(None) => return Ok(state),
        Err(e) => {
            state["problem"] = json!(e.to_string());
            return Ok(state);
        }
    };
    let id = &instance.spec.instance.id;
    state["instance"] = json!(id);
    if let Some(apps) = instance.config.get("allowed_apps") {
        state["allowedApps"] = apps.clone();
    }
    let enabled = config.desktop.enabled
        && config.mcp.allow_computer_use
        && instance.spec.instance.enabled
        && config.mcp.computer_use_instance.as_ref().is_none_or(|scope| scope == id)
        && state["allowedApps"].as_array().is_some_and(|a| !a.is_empty());
    state["enabled"] = json!(enabled);
    Ok(state)
}

async fn status(home: &Home, daemon: Option<&Client>) -> Result<Value, RpcError> {
    let mut state = saved_status(home)?;
    let Some(client) = daemon else { return Ok(state) };
    // Use the daemon's applied snapshot even if a different instance on
    // disk prevents loading the saved snapshot. Never forward the full config.
    let live = client.call("config/get", Value::Null).await?;
    if live.get("config") == Some(&Value::Null) {
        // A new daemon with no valid snapshot denies all MCP desktop calls.
        state["mcpEnabled"] = json!(false);
        state["enabled"] = json!(false);
        state["mcpInstance"] = Value::Null;
        state["problem"] = json!("The daemon has no active configuration. MCP desktop control is off. Check your saved settings.");
        return Ok(state);
    }
    let mcp = &live["config"]["mcp"];
    let active = mcp["allow_computer_use"].as_bool().ok_or_else(|| failure(Error::InvalidConfig))?;
    let master = &live["config"]["desktop"]["enabled"];
    let mut changed = state["desktopEnabled"] != *master || state["mcpInstance"] != mcp["computer_use_instance"];
    state["desktopEnabled"] = master.clone();
    state["mcpEnabled"] = json!(active);
    state["mcpInstance"] = mcp["computer_use_instance"].clone();
    let mut instances = live["instances"].as_array().into_iter().flatten().filter(|i| i["instance"]["plugin"] == "computer-use");
    let current = instances.next().filter(|_| instances.next().is_none());
    let id = current.map_or(Value::Null, |i| i["instance"]["id"].clone());
    let apps = current.and_then(|i| i["config"].get("allowed_apps")).cloned().unwrap_or_else(|| json!([]));
    changed |= state["instance"] != id || state["allowedApps"] != apps;
    state["instance"] = id.clone();
    state["allowedApps"] = apps;
    let enabled = active
        && master == true
        && current.is_some_and(|i| i["instance"]["enabled"] == true)
        && (state["mcpInstance"].is_null() || state["mcpInstance"] == id)
        && state["allowedApps"].as_array().is_some_and(|a| !a.is_empty());
    changed |= state["enabled"] != enabled;
    state["enabled"] = json!(enabled);
    if state["savedMcpEnabled"] != active {
        state["problem"] = if active {
            json!("MCP desktop control is still on in the daemon. Turn it off here to apply the saved setting.")
        } else {
            json!("MCP desktop control is off in the daemon but enabled in the saved settings. Check your configuration.")
        };
    } else if changed && state["problem"].is_null() {
        state["problem"] = json!("The daemon is using different computer permissions. Check your configuration before changing access.");
    }
    if enabled && let Some(id) = id.as_str() {
        let response = client.call("attributes/query", json!({"target":format!("{id}/computer")})).await.unwrap_or_default();
        let attrs = &response["attributes"];
        state["capturePermission"] = attrs["screen-capture-permission"].clone();
        state["inputPermission"] = attrs["input-control-permission"].clone();
        state["ready"] = json!(
            attrs["backend"] == "native"
                && attrs["interactive-session-available"] == true
                && state["capturePermission"] == "granted"
                && state["inputPermission"] == "granted"
        );
    }
    Ok(state)
}
