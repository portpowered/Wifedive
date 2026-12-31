//! The bundled agent plugin: the droid.
//!
//! A wake word (or a click, or a Port OS `assistant-session` message) starts
//! a session. The avatar window shows a VRM character that follows the
//! session's state, and carries the voice call. A `codex app-server` child
//! process is the brain: its agent turns use the shell and `portos mcp`.
//! With `voice = "wifedive"` the window is instead the face of a Skydive
//! call ([`wifedive`]).
//! See `docs/superpowers/specs/2026-12-10-agent-avatar-design.md`.

pub mod agents;
pub mod avatar;
pub mod character;
pub mod codex;
pub mod codex_bundle;
pub mod delegate;
pub mod doctor;
pub mod editable;
pub mod focus_back;
pub mod gestures;
pub mod grok_usage;
#[cfg(windows)]
pub mod hotkey;
pub mod machine;
pub mod memory;
pub mod plugin;
pub mod said;
pub mod settings;
pub mod surface;
pub mod tray;
pub mod voices;
pub mod vrm;
pub mod wake;
pub mod wifedive;
pub mod window_place;
pub mod window_size;
