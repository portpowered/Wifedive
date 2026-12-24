//! The computer-use plugin worker.
//!
//! By default it runs the backend the instance's `backend` setting names
//! in-process: `native` (Windows, Linux or macOS, the default) or `fake`. That
//! is right when the daemon runs in the user's own desktop session, as a
//! daemon the user started does. With `PORTOS_COMPUTER_USE_BROKER` (the
//! daemon's broker endpoint) and `PORTOS_COMPUTER_USE_SESSION` (a login
//! session) in its environment, it attaches to that session's helper
//! through the user-session broker instead, and the instance's `backend`
//! must match the helper's. The daemon does not set them yet: it starts the
//! broker endpoint once it can identify peers (M4).

use std::process::ExitCode;

use portos_computer_use::{ComputerUsePlugin, broker};

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let version = env!("CARGO_PKG_VERSION");
    match (std::env::var("PORTOS_COMPUTER_USE_BROKER"), std::env::var("PORTOS_COMPUTER_USE_SESSION")) {
        (Ok(endpoint), Ok(session)) => match broker::connect_worker(&endpoint, &session).await {
            Ok(remote) => portos_plugin_sdk::run_stdio(ComputerUsePlugin::new(remote), version).await,
            Err(e) => {
                eprintln!("portos-computer-use-worker: {}", e.message);
                return ExitCode::FAILURE;
            }
        },
        _ => portos_plugin_sdk::run_stdio(ComputerUsePlugin::local(), version).await,
    }
    ExitCode::SUCCESS
}
