//! The Skydive plugin worker. It runs in the daemon's session: the call
//! captures and drives the user's desktop, so the instance should use the
//! `user-session` lifecycle when the daemon may run as a service.

#![forbid(unsafe_code)]

use std::process::ExitCode;

use portos_skydive::SkydivePlugin;

/// Serves the plugin on stdin and stdout until the host closes them.
fn main() -> ExitCode {
    // Before anything can log: str0m and its ICE agent stay at info whatever RUST_LOG says (I13).
    portos_skydive_transport::log::init_stderr();
    // Per-monitor DPI aware (V2) before any call builds a capture pipeline: the display's size,
    // the pictures and the input coordinates are then all physical pixels. False when the host
    // set it already (or a manifest did); the pipeline warns if the process is still unaware.
    #[cfg(windows)]
    let _ = portos_windows_desktop::make_dpi_aware();
    let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(e) => {
            eprintln!("skydive: cannot start: {e}");
            return ExitCode::FAILURE;
        }
    };
    let plugin = SkydivePlugin::new();
    // Kept here so the last copy is dropped on this thread, not on the runtime: ending a call
    // blocks (a graceful stop, then the joins).
    let session = plugin.session();
    let analytics = plugin.analytics();
    runtime.block_on(portos_plugin_sdk::run_stdio(plugin, env!("CARGO_PKG_VERSION")));
    // The host has gone (it asked to shut down, or closed the pipe): a call still running ends
    // here, outside the runtime, before the runtime waits for its blocking threads. Closed, not
    // only ended: a `say` still on a blocking thread cannot start another call meanwhile.
    let _ = session.close();
    // Usage statistics' one request at exit (none when the instance's stop sent it already).
    analytics.finish();
    drop(runtime);
    drop(session);
    ExitCode::SUCCESS
}
