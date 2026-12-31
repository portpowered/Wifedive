//! Filesystem-driven configuration (architecture plan §6).
//!
//! - [`Home`]: the installation home layout and `portos init`.
//! - [`model`]: `portos.toml`, `instances.d/*.toml` and `plugin.toml` shapes.
//! - [`load_snapshot`]: loads one coherent snapshot and validates it without
//!   network access or worker side effects.
//! - [`plan`]: the pure reconcile planner (desired vs observed → actions).
//! - [`atomic_write`]: temp-write, fsync, rename.
//! - [`set_instance_publish`], [`set_instance_enabled`]: edit an instance
//!   file, keeping its comments.
//! - [`save_last_known_good`]: the last accepted configuration, for a start
//!   with a bad edit.

mod computer;
mod dev_trust;
mod edit;
mod home;
mod instances;
mod known_good;
mod load;
pub mod model;
mod plan;
mod releases;
mod schema;
pub mod signing;
pub mod statement_cache;
mod write;

pub use computer::{ComputerAccessError, computer_instance, refresh_computer_bundle, set_computer_access, valid_app_ids};
pub use dev_trust::{DevTrustError, enable_dev_plugin_trust};
pub use edit::{set_instance_enabled, set_instance_publish};
pub use home::{DEFAULT_DIR_NAME, HOME_ENV, Home, LAYOUT_FILE, LayoutError};
pub use instances::{
    InstanceEditError, create_instance, default_droid_voice, delete_instance, droid_instance, find_instance, merge_instance_config,
    needs_droid_setup, patch_instance_config, repin_instance, update_instance_config,
};
pub use known_good::{last_known_good_dir, load_last_known_good, save_last_known_good};
pub use load::{
    ConfigIssue, ConfigIssues, DesiredInstance, DesiredState, InstalledPlugin, Launch, Trust, TrustState, artifact_digest, bundled_plugin,
    bundled_plugin_dirs, bundled_plugin_dirs_beside, find_system_python, load_config, load_snapshot, read_plugin,
};
/// The product's name as a person sees it on Windows: the Start-menu shortcut,
/// the tray's tooltip and windows, and the messages that name the app.
/// `Port OS` alone stays the platform's name (and `Port OS Cloud` the service's).
pub const PRODUCT_NAME: &str = "Port OS Wifedive";

pub use plan::{Action, ObservedInstance, Plan, plan};
pub use releases::{
    InstallPluginError, InstalledRelease, RemovePluginError, install_plugin, installed_plugins, plugin_versions, refresh_plugin_copy,
    remove_plugin,
};
pub use schema::validate_against_schema;
pub use signing::SignatureStatus;
pub use write::atomic_write;
