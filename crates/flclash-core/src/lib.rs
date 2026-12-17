//! Core services for FlClash RS.
//!
//! This crate owns everything that is not egui:
//! - `model` / `error` / `paths`: shared data model, error type and filesystem layout.
//! - `ipc` / `core_process` / `engine`: Concord process lifecycle, JSON-RPC over
//!   a Unix socket, and the engine orchestration facade used by the GUI.
//! - `store` / `profile` / `import`: persistence, profile/config building and
//!   one-time import from the original FlClash data directory.
//! - `auto_update`: deterministic scheduling for subscription auto-updates.
//! - `session`: recover the invoking user's desktop session when launched via `sudo`.
//! - `helper`: host-side client for the privileged helper service that starts the
//!   core with root privileges for TUN mode.
//! - `system`: tray icon, GNOME system proxy, autostart and single instance.

pub mod auto_update;
pub mod core_process;
pub mod engine;
pub mod error;
pub mod helper;
pub mod import;
pub mod ipc;
pub mod model;
pub mod paths;
pub mod profile;
pub mod session;
pub mod store;
pub mod system;

pub use auto_update::AutoUpdateScheduler;
pub use error::{CoreError, Result};
pub use paths::Paths;
pub use store::Store;
