//! The Port OS runtime (architecture plan §3, §6, §9, §11, §11a).
//!
//! Every run mode (service, foreground daemon, embedded app-server, local
//! MCP, one-shot) builds the same [`Runtime`] from [`RuntimeDeps`] and only
//! swaps the lifetime source and the local API transport.

mod api;
pub mod broker;
mod call_history;
pub mod cloud;
mod deps;
pub mod diagnostics;
pub mod ipc;
mod lock;
pub mod logs;
mod runtime;
mod sign_in;
mod watch;

pub use api::{LOCAL_API_VERSION, LocalApi};
pub use call_history::recent_wifedive_calls;
pub use deps::{ConfigLoader, FileSecrets, IdSource, RuntimeDeps, SequentialIds, UuidIds};
pub use lock::{HandoverRequest, HomeLock, LockError};
pub use runtime::{
    DispatchReport, InstanceInfo, InstanceStatus, Origin, ReconcileReport, Runtime, RuntimeError, SharedAttributes, StepResult,
    read_installation_id,
};
pub use watch::watch_config;
