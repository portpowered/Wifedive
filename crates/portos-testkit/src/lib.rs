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
//! - [`browser`]: headless Chrome or Edge, driven over the `DevTools` protocol.

pub mod browser;
mod gateway;
mod home;
mod mock_light;
pub mod realtime;
mod spawner;
mod token_service;

pub use gateway::{FAKE_AUTH_LINK, FakeGateway, Upgrade as GatewayUpgrade, device_token};
pub use home::{TestHome, workspace_bin};
pub use mock_light::MockLight;
pub use spawner::InMemorySpawner;
pub use token_service::{FakeTokenService, Request as TokenServiceRequest, get as http_get, sign_in_with_browser};
