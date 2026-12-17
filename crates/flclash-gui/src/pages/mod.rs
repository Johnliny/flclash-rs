//! Pages. Each module exposes `State` (page-local state, `Default`) and
//! `ui(ui, cx, state)`.
//!
//! Paths are assigned in `docs/CONTRACTS.md` §2/§5.2:
//! - `dashboard`, `proxies` — ui-pages-1 (E)
//! - `profiles`, `requests`, `logs` — ui-pages-2 (F)
//! - `settings`, `about` — ui-pages-3 (G)

pub mod about;
pub mod dashboard;
pub mod logs;
pub mod profiles;
pub mod proxies;
pub mod requests;
pub mod settings;
