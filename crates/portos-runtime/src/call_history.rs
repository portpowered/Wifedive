use std::process::ExitStatus;

use portos_computer_use::call_history::CallHistory;
use portos_config::Home;
use portos_jsonrpc::RpcError;
use serde_json::Value;

/// Read a Wifedive instance's local call journal without starting the runtime or its worker.
pub fn recent_wifedive_calls(home: &Home, instance: &str, count: usize) -> Result<Vec<Value>, RpcError> {
    CallHistory::in_dir(&home.instance_data_dir(instance)).newest(count)
}

pub(crate) async fn record_crash(home: &Home, instance: &str, status: ExitStatus) {
    #[cfg(unix)]
    let signal = std::os::unix::process::ExitStatusExt::signal(&status);
    #[cfg(not(unix))]
    let signal = None;
    let history = CallHistory::in_dir(&home.instance_data_dir(instance));
    let result = crate::runtime::off_thread(move || history.crash(status.code(), signal)).await;
    if let Err(error) = result {
        let reason = error.data.as_ref().and_then(|d| d["reason"].as_str());
        tracing::warn!(instance, kind = error.kind(), reason, "{}", error.message);
    }
}
