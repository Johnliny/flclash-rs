//! Reusable UI components.
//!
//! The public surface follows `docs/CONTRACTS.md` §5.1 — page modules code
//! against these signatures. Implementations live in focused submodules:
//!
//! * [`buttons`] — filled / tonal / outlined / text / danger and icon buttons
//! * [`inputs`] — text & search fields, segmented control, switch, dropdown, chip
//! * [`layout`] — cards, blocks, page header, section titles, setting/toggle
//!   rows, empty states
//! * [`indicators`] — tone badges, latency pills, status dot, spinner
//! * [`overlays`] — modal, confirm dialog, toast stack
//! * [`chart`] — real-time traffic area chart
//!
//! Shared paint helpers (icon + label alignment, focus rings, value mixing)
//! live in the private `util` module so every hand-painted widget stays
//! visually consistent.

mod buttons;
mod chart;
mod indicators;
mod inputs;
mod layout;
mod overlays;
mod util;

pub use buttons::{
    danger_button, icon_button, icon_button_small, icon_button_tonal, outlined_button,
    primary_button, text_button, tonal_button,
};
pub use chart::traffic_chart;
pub use indicators::{badge, delay_badge, spinner, status_dot};
pub use inputs::{chip, dropdown, search_input, segmented, switch, text_input};
pub use layout::{block, card, empty_state, page_header, section_title, setting_row, toggle_row};
pub use overlays::{confirm_dialog, modal, toast_stack};

use flclash_core::model::NoticeLevel;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BadgeTone {
    Neutral,
    Primary,
    Success,
    Warning,
    Error,
}

#[derive(Clone, Debug)]
pub struct ToastItem {
    pub text: String,
    pub level: NoticeLevel,
    pub created: f64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ModalState {
    pub open: bool,
    pub close_requested: bool,
}

// ---------------------------------------------------------------------------
// Formatting helpers
// ---------------------------------------------------------------------------

/// Human-readable byte size (`512 B`, `1.2 KB`, `3.4 MB`, …).
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Throughput label (`1.2 MB/s`).
pub fn format_speed(bytes_per_sec: u64) -> String {
    format!("{}/s", format_bytes(bytes_per_sec))
}

/// Duration as `mm:ss` or `h:mm:ss` (negative values clamp to zero).
pub fn format_duration(secs: i64) -> String {
    let secs = secs.max(0);
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

/// Signed duration helper for "expires in / expired ago" style labels
/// (`-02:30` / `02:30`). Not part of the required contract; handy for pages.
#[allow(dead_code)]
pub fn format_signed(secs: i64) -> String {
    if secs < 0 {
        format!("-{}", format_duration(-secs))
    } else {
        format_duration(secs)
    }
}
