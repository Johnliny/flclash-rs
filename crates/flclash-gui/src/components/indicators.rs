//! Indicators: tone pills, latency badges, status dots and the loading
//! spinner.
//!
//! Badge colours mirror the tone formula used by the page-level pills
//! (`proxies.rs::tone_colors`, `dashboard.rs::status_pill_colors`): a tinted
//! wash of the accent with a lightened (dark) / darkened (light) label.

use std::f32::consts::TAU;

use eframe::egui::{Color32, Response, Sense, Stroke, Ui, vec2};
use flclash_core::model::{DelayStatus, Lang};

use crate::i18n::tr;
use crate::theme::{self, Palette};

use super::BadgeTone;
use super::util;

const BADGE_H: f32 = 22.0;
const BADGE_PAD_X: f32 = 9.0;
const BADGE_FONT: f32 = 12.0;

/// Foreground + background for a badge tone, matching the page helpers so a
/// badge and a custom page pill of the same tone read as one system.
pub(crate) fn tone_colors(tone: BadgeTone, p: &Palette, dark: bool) -> (Color32, Color32) {
    let (base, bg_alpha) = match tone {
        BadgeTone::Primary => (p.primary, if dark { 51 } else { 36 }),
        BadgeTone::Success => (p.success, if dark { 51 } else { 36 }),
        BadgeTone::Warning => (p.warning, if dark { 51 } else { 36 }),
        BadgeTone::Error => (p.error, if dark { 51 } else { 36 }),
        BadgeTone::Neutral => (p.on_surface_variant, if dark { 36 } else { 26 }),
    };
    let fg = match tone {
        BadgeTone::Neutral => p.on_surface_variant,
        _ if dark => util::mix(base, Color32::WHITE, 0.45),
        _ => util::mix(base, Color32::BLACK, 0.35),
    };
    (fg, util::alpha(base, bg_alpha))
}

/// Rounded pill label in a tone wash. Content-sized; height 22.
pub fn badge(ui: &mut Ui, text: &str, tone: BadgeTone) -> Response {
    let theme = theme::current(ui.ctx());
    let p = theme.palette.clone();
    let dark = theme.dark;
    let (fg, bg) = tone_colors(tone, &p, dark);
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), theme::medium(BADGE_FONT), fg);
    let w = (galley.size().x + BADGE_PAD_X * 2.0).ceil();
    let (rect, resp) = ui.allocate_exact_size(vec2(w, BADGE_H), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, BADGE_H * 0.5, bg);
    painter.galley(
        egui::pos2(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        fg,
    );
    resp
}

/// Latency pill: green under 600 ms, amber at/above, red for failures and a
/// muted dash when untested.
pub fn delay_badge(ui: &mut Ui, status: DelayStatus, lang: Lang) -> Response {
    let (text, tone) = match status {
        DelayStatus::Untested => (tr(lang, "未测试", "Untested").to_string(), BadgeTone::Neutral),
        DelayStatus::Ok(ms) if ms < 600 => (format!("{ms} ms"), BadgeTone::Success),
        DelayStatus::Ok(ms) => (format!("{ms} ms"), BadgeTone::Warning),
        DelayStatus::Timeout => (tr(lang, "超时", "Timeout").to_string(), BadgeTone::Error),
        DelayStatus::Failed => (tr(lang, "失败", "Failed").to_string(), BadgeTone::Error),
    };
    badge(ui, &text, tone)
}

/// Small coloured status dot.
pub fn status_dot(ui: &mut Ui, color: Color32, size: f32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    let center = rect.center();
    // Soft halo so the dot stays visible on both light and dark surfaces.
    ui.painter().circle_filled(center, size * 0.5 + 2.0, util::alpha(color, 34));
    ui.painter().circle_filled(center, size * 0.5, color);
    resp
}

/// 18 pt rotating arc spinner. Requests repaint so it animates inside
/// otherwise idle frames.
pub fn spinner(ui: &mut Ui) {
    const SIZE: f32 = 18.0;
    let p = theme::palette(ui.ctx());
    let (rect, _) = ui.allocate_exact_size(vec2(SIZE, SIZE), Sense::hover());
    let center = rect.center();
    let radius = 7.0;
    let painter = ui.painter();

    // Track ring.
    painter.circle_stroke(center, radius, Stroke::new(1.8, util::alpha(p.primary, 44)));

    // Comet arc: sweep 260°, fading from faint tail to solid head.
    let t = ui.input(|i| i.time) as f32;
    let start = (t * 3.6) % TAU;
    let sweep = 260f32.to_radians();
    const SEGS: usize = 18;
    let mut prev = center + vec2(radius * start.cos(), radius * start.sin());
    for i in 1..=SEGS {
        let f = i as f32 / SEGS as f32;
        let a = start + sweep * f;
        let cur = center + vec2(radius * a.cos(), radius * a.sin());
        let alpha = (30.0 + 225.0 * f.powf(1.6)).round() as u8;
        painter.line_segment([prev, cur], Stroke::new(2.3, util::alpha(p.primary, alpha)));
        prev = cur;
    }
    // Round caps.
    let head = center + vec2(radius * (start + sweep).cos(), radius * (start + sweep).sin());
    let tail = center + vec2(radius * start.cos(), radius * start.sin());
    painter.circle_filled(head, 1.15, p.primary);
    painter.circle_filled(tail, 1.15, util::alpha(p.primary, 34));

    ui.ctx().request_repaint();
}

/// Raw circular spinner at an arbitrary size (used by empty/loading cards).
#[allow(dead_code)]
pub(crate) fn spinner_sized(ui: &mut Ui, size: f32, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    let center = rect.center();
    let radius = size * 0.5 - 2.5;
    let painter = ui.painter();
    painter.circle_stroke(center, radius, Stroke::new(2.0, util::alpha(color, 44)));
    let t = ui.input(|i| i.time) as f32;
    let start = (t * 3.6) % TAU;
    let sweep = 250f32.to_radians();
    let mut prev = center + vec2(radius * start.cos(), radius * start.sin());
    for i in 1..=20 {
        let f = i as f32 / 20.0;
        let a = start + sweep * f;
        let cur = center + vec2(radius * a.cos(), radius * a.sin());
        let alpha = (26.0 + 230.0 * f.powf(1.5)).round() as u8;
        painter.line_segment([prev, cur], Stroke::new(2.4, util::alpha(color, alpha)));
        prev = cur;
    }
    ui.ctx().request_repaint();
}
