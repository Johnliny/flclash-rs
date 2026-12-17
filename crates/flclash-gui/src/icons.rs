//! Icon re-exports. The UI uses the Phosphor icon font.
//!
//! Owner: ui-design (D). Pages may use `egui_phosphor::regular::*` directly;
//! this module re-exports the set in common use.

pub use egui_phosphor::regular::*;

// Mapping used across the app (kept here for reference):
// - Dashboard: `HOUSE`
// - Proxies: `SHARE_NETWORK` / `GIT_BRANCH`
// - Profiles: `STACK` / `FOLDERS`
// - Requests: `SWAP` / `ARROWS_LEFT_RIGHT`
// - Logs: `SCROLL` / `LIST_BULLETS`
// - Settings: `GEAR_SIX`
// - About: `INFO`
// - Resources: `DATABASE`
// - Engine: `PLAY` / `STOP`
// - Actions: `ARROWS_CLOCKWISE`, `TRASH`, `PENCIL_SIMPLE`, `PLUS`, `CHECK`, `X`,
//   `MAGNIFYING_GLASS`, `LIGHTNING`, `GLOBE`, `SHIELD_CHECK`
