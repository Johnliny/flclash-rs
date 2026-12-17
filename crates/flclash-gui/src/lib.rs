//! egui desktop UI for FlClash RS.
//!
//! Module ownership:
//! - `app` (shell) — lead
//! - `theme`, `icons`, `i18n`, `components` — ui-design (D)
//! - `pages::{dashboard, proxies}` — ui-pages-1 (E)
//! - `pages::{profiles, requests, logs}` — ui-pages-2 (F)
//! - `pages::{settings, about}` — ui-pages-3 (G)

pub mod app;
pub mod components;
pub mod demo;
pub mod i18n;
pub mod icons;
pub mod pages;
pub mod theme;
