//! Mock light plugin worker for process and end-to-end tests. Never shipped.

#[tokio::main(flavor = "current_thread")]
async fn main() {
    // The host starts workers in their data directory. Tests read this file
    // to check that no worker outlives its runtime (test plan F23).
    let _ = std::fs::write("worker.pid", format!("{}\n", std::process::id()));
    eprintln!("mock light worker started");
    portos_plugin_sdk::run_stdio(portos_testkit::MockLight::default(), "0.1.0").await;
}
