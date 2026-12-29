//! Shared test fixtures (test plan §3). Nothing here is shipped.
//!
//! - [`MockLight`]: a deterministic light plugin implementing power on/off.
//!   It runs in-process or as the `portos-mock-light-worker` subprocess.
//! - [`TestHome`]: a temporary installation home with the mock plugin
//!   installed and instances written.
//! - [`workspace_bin`]: locates workspace binaries built by `cargo build`.
//! - [`FakeTokenService`]: the Port OS token service over HTTP on loopback.
//! - [`FakeGateway`]: the Port OS device gateway over WebSocket on loopback.
//! - [`realtime`]: a fake `OpenAI` realtime WebRTC peer for the droid's page.
//! - `skydive` (feature `skydive`): a fake Skydive server, scriptable, on loopback, and
//!   `TestHome::install_wifedive`, the Wifedive plugin calling it with the fake sign-in.
//! - `gpt_live` (feature `gpt_live`): a fake `OpenAI` Live service, which a droid's `GptLiveModel`
//!   calls and the test plays, on loopback.
//! - [`browser`]: headless Chrome or Edge, driven over the `DevTools` protocol.
//! - [`app_log`]: a loopback page server that keeps what the page posts to `/log` (the golden apps).
//! - [`FakeGa`]: a fake GA4 Measurement Protocol endpoint on loopback (Wifedive's usage statistics).

pub mod app_log;
pub mod browser;
#[cfg(feature = "droid")]
pub mod droid;
pub mod ga;
mod gateway;
#[cfg(feature = "gpt_live")]
pub mod gpt_live;
mod home;
mod mock_light;
pub mod realtime;
#[cfg(feature = "skydive")]
pub mod skydive;
mod spawner;
mod token_service;
#[cfg(feature = "skydive")]
mod wifedive;

pub use ga::{FakeGa, GaRequest};
pub use gateway::{FAKE_AUTH_LINK, FakeGateway, Upgrade as GatewayUpgrade, device_token};
pub use home::{TestHome, workspace_bin};
pub use mock_light::MockLight;
pub use spawner::InMemorySpawner;
pub use token_service::{FakeTokenService, Request as TokenServiceRequest};
#[cfg(feature = "skydive")]
pub use wifedive::{NO_ANALYTICS_ENDPOINT, SignallingTap, WIFEDIVE_INSTANCE, WIFEDIVE_VERSION};

/// The session id the fake server hands out.
pub const FAKE_SESSION_ID: &str = "sess_fake";
/// The inert credentials used by fake Codex and recognized by the debug Wifedive worker.
pub const FAKE_ACCOUNT_ID: &str = "fake-account";
pub const FAKE_TOKEN: &str = "fake-token";

/// Writes the fake Codex sign-in to an isolated test home.
pub fn write_fake_codex_auth(path: &std::path::Path) -> std::io::Result<()> {
    let sign_in = serde_json::json!({"tokens": {"access_token": FAKE_TOKEN, "account_id": FAKE_ACCOUNT_ID}});
    portos_config::atomic_write(path, sign_in.to_string().as_bytes())
}
