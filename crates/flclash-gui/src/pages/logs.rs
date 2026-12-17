//! Logs page: a dense, live-tailing log console.
//!
//! Layout: header (title + live counter; right side: follow, pause, copy,
//! clear), a toolbar row with the level filter chips and the search field, and
//! a full-height console. The console is virtualized with
//! `ScrollArea::show_rows` so only visible rows are laid out, sticks to the
//! newest entry while "follow" is on (scrolling up turns follow off), and
//! freezes a copy of the engine log buffer while paused.

use std::time::Duration;

use chrono::TimeZone;
use eframe::egui::{
    self, Align, Align2, Color32, FontId, Layout, Pos2, Rect, RichText, Sense, Stroke, Ui, pos2,
    vec2,
};
use egui_phosphor::regular as ic;
use flclash_core::model::{EngineSnapshot, Lang, LogEntry, LogLevel};

use crate::app::PageCtx;
use crate::components;
use crate::i18n::{is_zh, tr};
use crate::theme::Palette;

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

/// Multi-select level filter; every level starts enabled.
#[derive(Clone, Copy, Debug)]
struct Levels {
    debug: bool,
    info: bool,
    warning: bool,
    error: bool,
}

impl Default for Levels {
    fn default() -> Self {
        Self {
            debug: true,
            info: true,
            warning: true,
            error: true,
        }
    }
}

impl Levels {
    fn on(&self, index: usize) -> bool {
        match index {
            0 => self.debug,
            1 => self.info,
            2 => self.warning,
            _ => self.error,
        }
    }

    fn toggle(&mut self, index: usize) {
        match index {
            0 => self.debug = !self.debug,
            1 => self.info = !self.info,
            2 => self.warning = !self.warning,
            _ => self.error = !self.error,
        }
    }

    fn all(&self) -> bool {
        self.debug && self.info && self.warning && self.error
    }

    fn any(&self) -> bool {
        self.debug || self.info || self.warning || self.error
    }
}

/// Page state persisted across frames.
pub struct State {
    levels: Levels,
    /// Search text (also settable by demo automation).
    pub search: String,
    /// Freeze the list; the frozen copy is captured lazily on the next frame.
    pub paused: bool,
    /// Engine log buffer captured when the list was paused.
    frozen: Option<Vec<LogEntry>>,
    /// Entries with `time <= cleared_before` are hidden; only the local view
    /// is cleared, the engine buffer keeps growing.
    pub cleared_before: i64,
    /// Tail the newest entry (on by default).
    pub follow: bool,
    /// Set when follow is turned on so the next frame jumps to the bottom.
    pub jump_pending: bool,
    /// When the visible rows were last copied, for the "Copied" hint.
    copied_at: Option<i64>,
}

impl State {
    fn new() -> Self {
        Self {
            levels: Levels::default(),
            search: String::new(),
            paused: false,
            frozen: None,
            cleared_before: 0,
            follow: true,
            jump_pending: false,
            copied_at: None,
        }
    }
}

/// `#[derive(Default)]` would give `follow: false`; the page starts tailing.
impl Default for State {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// Newest entries kept on screen.
const MAX_DISPLAY: usize = 1000;
const ROW_H: f32 = 24.0;
const SEARCH_W: f32 = 240.0;
const REPAINT: Duration = Duration::from_millis(500);
const TIME_W: f32 = 60.0;
const TAG_W: f32 = 44.0;
const TAG_H: f32 = 18.0;
const COPIED_SHOW_MS: i64 = 1800;

const TAGS: [&str; 4] = ["DEBUG", "INFO", "WARN", "ERROR"];

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

pub fn ui(ui: &mut Ui, cx: &mut PageCtx, state: &mut State) {
    let pal = cx.theme.palette.clone();
    let lang = cx.lang;
    let now_ms = cx.now_ms;
    // Render from the shell's active snapshot (live engine or demo fixture);
    // actions still go through `cx.engine`.
    let snapshot = cx.snapshot.clone();

    // Capture the frozen buffer lazily too, so a pause set from outside still
    // shows a stable list.
    if state.paused && state.frozen.is_none() {
        state.frozen = Some(snapshot.logs.iter().cloned().collect());
    }

    let (counts, cleared_total) = level_counts(state, &snapshot);
    let visible_n = visible_count(state, &snapshot);
    let searching = !state.search.trim().is_empty();
    let filtered = searching || !state.levels.all();
    let subtitle = subtitle_text(
        lang,
        state.paused,
        filtered,
        state.cleared_before > 0,
        visible_n,
        cleared_total,
    );

    // --- Header -----------------------------------------------------------
    let mut copy_clicked = false;
    let mut pause_clicked = false;
    let mut clear_clicked = false;
    components::page_header(
        ui,
        tr(lang, "日志", "Logs"),
        Some(&subtitle),
        |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let rtl = ui.layout().prefer_right_to_left();
            // Visual left-to-right: Follow, Pause/Resume, Copy, Clear. A
            // right-to-left parent places the first added item rightmost, so
            // add in reverse there.
            let mut order = [
                Act::FollowLabel,
                Act::FollowSwitch,
                Act::Pause,
                Act::Copy,
                Act::Clear,
            ];
            if rtl {
                order.reverse();
            }
            for act in order {
                match act {
                    Act::FollowLabel => {
                        ui.label(
                            RichText::new(tr(lang, "跟随最新", "Follow"))
                                .size(12.5)
                                .color(pal.on_surface_variant),
                        );
                    }
                    Act::FollowSwitch => {
                        let resp = components::switch(ui, &mut state.follow);
                        if resp.changed() && state.follow {
                            state.jump_pending = true;
                        }
                    }
                    Act::Pause => {
                        let (icon, label) = if state.paused {
                            (ic::PLAY, tr(lang, "继续", "Resume"))
                        } else {
                            (ic::PAUSE, tr(lang, "暂停", "Pause"))
                        };
                        if components::tonal_button(ui, label, Some(icon)).clicked() {
                            pause_clicked = true;
                        }
                    }
                    Act::Copy => {
                        let resp = components::outlined_button(
                            ui,
                            tr(lang, "复制", "Copy"),
                            Some(ic::COPY),
                        )
                        .on_hover_text(tr(
                            lang,
                            "复制当前筛选后可见的日志",
                            "Copy the currently visible logs",
                        ));
                        if resp.clicked() {
                            copy_clicked = true;
                        }
                    }
                    Act::Clear => {
                        let resp = components::outlined_button(
                            ui,
                            tr(lang, "清空", "Clear"),
                            Some(ic::TRASH),
                        )
                        .on_hover_text(tr(
                            lang,
                            "仅清空本地显示，不影响核心日志缓冲",
                            "Clears the local view only; the core log buffer keeps growing",
                        ));
                        if resp.clicked() {
                            clear_clicked = true;
                        }
                    }
                }
            }
        },
    );

    // Header actions are applied after the closure so the toolbar and the
    // console in this same frame see the new state.
    if copy_clicked {
        let (text, n) = copy_text(state, &snapshot);
        if n > 0 {
            ui.ctx().copy_text(text);
            state.copied_at = Some(now_ms);
            ui.ctx().request_repaint();
        }
    }
    if pause_clicked {
        if state.paused {
            state.paused = false;
            state.frozen = None;
            if state.follow {
                state.jump_pending = true;
            }
        } else {
            state.paused = true;
            state.frozen = Some(snapshot.logs.iter().cloned().collect());
        }
    }
    if clear_clicked {
        state.cleared_before = now_ms;
        state.copied_at = None;
    }

    // --- Toolbar: level chips + search ------------------------------------
    ui.add_space(10.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        for (idx, tag) in TAGS.iter().enumerate() {
            let text = format!("{tag} {}", counts[idx]);
            let selected = state.levels.on(idx);
            if components::chip(ui, &text, selected).clicked() {
                state.levels.toggle(idx);
            }
        }
        let copied = state
            .copied_at
            .map(|t| now_ms - t < COPIED_SHOW_MS)
            .unwrap_or(false);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            components::search_input(
                ui,
                "logs-search",
                &mut state.search,
                tr(lang, "搜索日志内容…", "Search log text…"),
                SEARCH_W,
            );
            if copied {
                ui.label(
                    RichText::new(format!("{} {}", ic::CHECK, tr(lang, "已复制", "Copied")))
                        .size(11.5)
                        .color(pal.success),
                );
            }
        });
    });
    ui.add_space(8.0);

    // --- Console ----------------------------------------------------------
    let follow = state.follow;
    let jump = state.jump_pending;
    state.jump_pending = false;
    let entries = visible(state, &snapshot);

    let panel_h = (ui.available_height() - 4.0).max(120.0);
    let mut at_bottom = true;
    let frame = egui::Frame::new()
        .fill(pal.card)
        .stroke(Stroke::new(1.0, pal.outline_variant))
        .corner_radius(12.0)
        .inner_margin(egui::Margin::symmetric(6, 6));
    frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.set_min_height((panel_h - 12.0).max(80.0));
        if entries.is_empty() {
            let (icon, title, hint) = empty_copy(
                lang,
                cleared_total,
                state.cleared_before,
                searching,
                state.levels.any(),
            );
            let pre = ((panel_h - 170.0) * 0.42).clamp(0.0, 240.0);
            ui.add_space(pre);
            components::empty_state(ui, icon, title, hint);
        } else {
            ui.spacing_mut().item_spacing.y = 0.0;
            let mut scroll = egui::ScrollArea::vertical()
                .id_salt("logs-scroll")
                .auto_shrink([false, false])
                .max_height((panel_h - 12.0).max(80.0))
                .stick_to_bottom(follow);
            if jump {
                // Any huge offset is clamped to the bottom; this also re-arms
                // egui's stick-to-end state.
                scroll = scroll.vertical_scroll_offset(1.0e9);
            }
            let out = scroll.show_rows(ui, ROW_H, entries.len(), |ui, range| {
                for i in range {
                    log_row(ui, &pal, &entries[i]);
                }
            });
            at_bottom = out.state.clamped_offset().y + out.inner_rect.height()
                >= out.content_size.y - 6.0;
        }
    });

    // Scrolling away from the newest entry turns follow off; the toggle then
    // reflects reality and new entries stop yanking the view.
    if state.follow && !at_bottom {
        state.follow = false;
        ui.ctx().request_repaint();
    }

    ui.ctx().request_repaint_after(REPAINT);
}

#[derive(Clone, Copy)]
enum Act {
    FollowLabel,
    FollowSwitch,
    Pause,
    Copy,
    Clear,
}

// ---------------------------------------------------------------------------
// Rows
// ---------------------------------------------------------------------------

fn log_row(ui: &mut Ui, pal: &Palette, entry: &LogEntry) {
    let width = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(vec2(width, ROW_H), Sense::hover());
    if resp.hovered() {
        let hl = rect.shrink2(vec2(2.0, 1.0));
        ui.painter()
            .rect_filled(hl, 6.0, mix(pal.card, pal.on_surface, 0.06));
    }

    let idx = level_index(entry.level);
    let tag_color = level_color(idx, pal);
    let tag_bg = mix(pal.card, tag_color, 0.16);
    let text_color = match entry.level {
        LogLevel::Error => pal.error,
        LogLevel::Debug => pal.on_surface_variant,
        _ => pal.on_surface,
    };

    let cy = rect.center().y;
    let left = rect.left() + 8.0;
    let time_font = FontId::monospace(11.0);
    let tag_font = FontId::proportional(9.5);
    let text_font = FontId::monospace(11.5);

    paint_text(
        ui,
        pos2(left, cy),
        &format_clock(entry.time),
        &time_font,
        pal.on_surface_variant,
    );

    let tag_left = left + TIME_W;
    let tag_rect = Rect::from_min_size(pos2(tag_left, cy - TAG_H * 0.5), vec2(TAG_W, TAG_H));
    ui.painter().rect_filled(tag_rect, 5.0, tag_bg);
    ui.painter().text(
        tag_rect.center(),
        Align2::CENTER_CENTER,
        TAGS[idx],
        tag_font,
        tag_color,
    );

    let text_left = tag_left + TAG_W + 10.0;
    let max_w = (rect.right() - 8.0 - text_left).max(20.0);
    let shown = ellipsize(ui, &entry.text, &text_font, max_w);
    let truncated = shown != entry.text;
    paint_text(ui, pos2(text_left, cy), &shown, &text_font, text_color);

    if truncated {
        let _ = resp.on_hover_ui(|ui| {
            ui.set_max_width(640.0);
            ui.label(
                RichText::new(&entry.text)
                    .font(FontId::monospace(11.5))
                    .color(pal.on_surface),
            );
        });
    }
}

// ---------------------------------------------------------------------------
// Filtering
// ---------------------------------------------------------------------------

fn level_index(level: LogLevel) -> usize {
    match level {
        LogLevel::Debug => 0,
        LogLevel::Info => 1,
        LogLevel::Warning => 2,
        LogLevel::Error => 3,
        // Silent / Unknown lines are not expected in the buffer; treat them
        // as informational so they stay visible under the INFO filter.
        LogLevel::Silent | LogLevel::Unknown => 1,
    }
}

fn level_color(index: usize, pal: &Palette) -> Color32 {
    match index {
        0 => pal.on_surface_variant,
        1 => pal.primary,
        2 => pal.warning,
        _ => pal.error,
    }
}

fn matches(state: &State, entry: &LogEntry, query: &str) -> bool {
    entry.time > state.cleared_before
        && state.levels.on(level_index(entry.level))
        && (query.is_empty() || entry.text.to_lowercase().contains(query))
}

/// Visit every entry in the active source: the frozen buffer while paused,
/// the live engine buffer otherwise.
fn each_entry<'a>(state: &'a State, snapshot: &'a EngineSnapshot, mut f: impl FnMut(&'a LogEntry)) {
    if state.paused {
        if let Some(frozen) = state.frozen.as_ref() {
            for entry in frozen {
                f(entry);
            }
        }
    } else {
        for entry in snapshot.logs.iter() {
            f(entry);
        }
    }
}

/// Filtered entries in chronological order (newest at the bottom), capped to
/// the newest [`MAX_DISPLAY`] entries.
fn visible<'a>(state: &'a State, snapshot: &'a EngineSnapshot) -> Vec<&'a LogEntry> {
    let query = state.search.trim().to_lowercase();
    let mut out: Vec<&'a LogEntry> = Vec::new();
    each_entry(state, snapshot, |entry| {
        if matches(state, entry, &query) {
            out.push(entry);
        }
    });
    if out.len() > MAX_DISPLAY {
        out.drain(..out.len() - MAX_DISPLAY);
    }
    out
}

fn visible_count(state: &State, snapshot: &EngineSnapshot) -> usize {
    let query = state.search.trim().to_lowercase();
    let mut n = 0usize;
    each_entry(state, snapshot, |entry| {
        if matches(state, entry, &query) {
            n += 1;
        }
    });
    n.min(MAX_DISPLAY)
}

/// Per-level counts plus the total after the local clear, before level and
/// search filtering (so the chips keep showing how much each level holds).
fn level_counts(state: &State, snapshot: &EngineSnapshot) -> ([usize; 4], usize) {
    let mut counts = [0usize; 4];
    let mut total = 0usize;
    each_entry(state, snapshot, |entry| {
        if entry.time <= state.cleared_before {
            return;
        }
        counts[level_index(entry.level)] += 1;
        total += 1;
    });
    (counts, total)
}

/// Plain-text dump of the visible rows, oldest first, for the clipboard.
fn copy_text(state: &State, snapshot: &EngineSnapshot) -> (String, usize) {
    let entries = visible(state, snapshot);
    let mut out = String::new();
    for entry in &entries {
        out.push_str(&format!(
            "{} {:<5} {}\n",
            format_clock(entry.time),
            TAGS[level_index(entry.level)],
            entry.text
        ));
    }
    (out, entries.len())
}

// ---------------------------------------------------------------------------
// Copy / formatting
// ---------------------------------------------------------------------------

fn subtitle_text(
    lang: Lang,
    paused: bool,
    filtered: bool,
    cleared: bool,
    visible: usize,
    total: usize,
) -> String {
    let zh = is_zh(lang);
    if paused {
        if filtered {
            if zh {
                format!("已暂停 · 显示 {visible} / 共 {total} 条")
            } else {
                format!("Paused · showing {visible} of {total}")
            }
        } else if zh {
            format!("已暂停 · {total} 条日志")
        } else {
            format!(
                "Paused · {total} entr{}",
                if total == 1 { "y" } else { "ies" }
            )
        }
    } else if cleared && total == 0 {
        if zh {
            "已清空 · 等待新日志".to_string()
        } else {
            "Cleared · waiting for new logs".to_string()
        }
    } else if filtered {
        if zh {
            format!("显示 {visible} / 共 {total} 条日志 · 实时更新")
        } else {
            format!("Showing {visible} of {total} entries · live")
        }
    } else if zh {
        format!("{total} 条日志 · 实时更新")
    } else {
        format!(
            "{total} entr{} · live",
            if total == 1 { "y" } else { "ies" }
        )
    }
}

fn empty_copy(
    lang: Lang,
    cleared_total: usize,
    cleared_before: i64,
    searching: bool,
    any_levels: bool,
) -> (&'static str, &'static str, &'static str) {
    if cleared_total == 0 {
        if cleared_before > 0 {
            (
                ic::ERASER,
                tr(lang, "日志已清空", "Logs cleared"),
                tr(lang, "新日志会继续显示在这里", "New entries keep appearing here"),
            )
        } else {
            (
                ic::SCROLL,
                tr(lang, "暂无日志", "No logs yet"),
                tr(
                    lang,
                    "核心产生日志后会实时显示在这里",
                    "Logs appear here in real time once the core emits them",
                ),
            )
        }
    } else if searching {
        (
            ic::MAGNIFYING_GLASS,
            tr(lang, "没有匹配的日志", "No matching logs"),
            tr(
                lang,
                "尝试更换搜索关键词或调整级别筛选",
                "Try a different search term or level filter",
            ),
        )
    } else if !any_levels {
        (
            ic::MAGNIFYING_GLASS,
            tr(lang, "没有匹配的日志", "No matching logs"),
            tr(lang, "至少选择一个日志级别", "Select at least one log level"),
        )
    } else {
        (
            ic::SCROLL,
            tr(lang, "暂无日志", "No logs yet"),
            tr(
                lang,
                "核心产生日志后会实时显示在这里",
                "Logs appear here in real time once the core emits them",
            ),
        )
    }
}

fn format_clock(ms: i64) -> String {
    match chrono::Local.timestamp_millis_opt(ms).single() {
        Some(dt) => dt.format("%H:%M:%S").to_string(),
        None => "--:--:--".to_string(),
    }
}

// ---------------------------------------------------------------------------
// Painting helpers
// ---------------------------------------------------------------------------

/// Alpha-blend `a` towards `b` by `t` (`0..=1`).
fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let lerp = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_unmultiplied(
        lerp(a.r(), b.r()),
        lerp(a.g(), b.g()),
        lerp(a.b(), b.b()),
        lerp(a.a(), b.a()),
    )
}

fn text_w(ui: &Ui, text: &str, font: &FontId) -> f32 {
    ui.painter()
        .layout_no_wrap(text.to_owned(), font.clone(), Color32::WHITE)
        .size()
        .x
}

fn ellipsize(ui: &Ui, text: &str, font: &FontId, max_width: f32) -> String {
    if text_w(ui, text, font) <= max_width {
        return text.to_owned();
    }
    if max_width <= 0.0 {
        return String::new();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut lo = 0usize;
    let mut hi = chars.len();
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        let mut candidate: String = chars[..mid].iter().collect();
        candidate.push('…');
        if text_w(ui, &candidate, font) <= max_width {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let mut out: String = chars[..lo].iter().collect();
    out.push('…');
    out
}

fn paint_text(ui: &Ui, pos: Pos2, text: &str, font: &FontId, color: Color32) -> f32 {
    let w = text_w(ui, text, font);
    ui.painter()
        .text(pos, Align2::LEFT_CENTER, text, font.clone(), color);
    w
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(level: LogLevel, time: i64, text: &str) -> LogEntry {
        LogEntry {
            level,
            time,
            text: text.to_string(),
        }
    }

    fn snapshot(entries: Vec<LogEntry>) -> EngineSnapshot {
        let mut snap = EngineSnapshot::default();
        for e in entries {
            snap.logs.push_back(e);
        }
        snap
    }

    #[test]
    fn level_tags_and_indexes() {
        assert_eq!(level_index(LogLevel::Debug), 0);
        assert_eq!(level_index(LogLevel::Info), 1);
        assert_eq!(level_index(LogLevel::Warning), 2);
        assert_eq!(level_index(LogLevel::Error), 3);
        assert_eq!(level_index(LogLevel::Unknown), 1);
        assert_eq!(TAGS[level_index(LogLevel::Warning)], "WARN");
    }

    #[test]
    fn default_state_shows_all_levels_and_follows() {
        let state = State::default();
        assert!(state.levels.all());
        assert!(state.follow);
        assert!(!state.paused);
        assert_eq!(state.cleared_before, 0);
    }

    #[test]
    fn level_filter_hides_deselected_levels() {
        let snap = snapshot(vec![
            entry(LogLevel::Debug, 1, "d"),
            entry(LogLevel::Info, 2, "i"),
            entry(LogLevel::Warning, 3, "w"),
            entry(LogLevel::Error, 4, "e"),
        ]);
        let mut state = State::default();
        assert_eq!(visible(&state, &snap).len(), 4);
        state.levels.debug = false;
        let texts: Vec<&str> = visible(&state, &snap).iter().map(|e| e.text.as_str()).collect();
        assert_eq!(texts, vec!["i", "w", "e"]);
        state.levels.error = false;
        assert_eq!(visible(&state, &snap).len(), 2);
        assert_eq!(visible_count(&state, &snap), 2);
    }

    #[test]
    fn search_is_case_insensitive_on_text_only() {
        let snap = snapshot(vec![
            entry(LogLevel::Info, 1, "Connected to Example.COM"),
            entry(LogLevel::Info, 2, "dns lookup failed"),
        ]);
        let mut state = State::default();
        state.search = "  example.com ".to_string();
        let found = visible(&state, &snap);
        assert_eq!(found.len(), 1);
        assert!(found[0].text.contains("Example.COM"));
        state.search = "DNS".to_string();
        assert_eq!(visible(&state, &snap).len(), 1);
        state.search = "no-such-term".to_string();
        assert!(visible(&state, &snap).is_empty());
        assert_eq!(visible_count(&state, &snap), 0);
    }

    #[test]
    fn cleared_before_hides_old_entries_only() {
        let snap = snapshot(vec![
            entry(LogLevel::Info, 100, "old"),
            entry(LogLevel::Info, 200, "at-clear"),
            entry(LogLevel::Info, 201, "new"),
        ]);
        let mut state = State::default();
        state.cleared_before = 200;
        let texts: Vec<&str> = visible(&state, &snap).iter().map(|e| e.text.as_str()).collect();
        assert_eq!(texts, vec!["new"]);
        let (counts, total) = level_counts(&state, &snap);
        assert_eq!(total, 1);
        assert_eq!(counts[1], 1);
    }

    #[test]
    fn level_counts_counts_after_clear_before_filters() {
        let snap = snapshot(vec![
            entry(LogLevel::Debug, 1, "debug-x"),
            entry(LogLevel::Info, 2, "info-x"),
            entry(LogLevel::Warning, 3, "warn-x"),
            entry(LogLevel::Error, 4, "error-x"),
        ]);
        let mut state = State::default();
        state.levels.debug = false;
        state.search = "x".to_string();
        let (counts, total) = level_counts(&state, &snap);
        assert_eq!(counts, [1, 1, 1, 1]);
        assert_eq!(total, 4);
        // Counts ignore the level/search filters; the visible list applies them.
        assert_eq!(visible_count(&state, &snap), 3);
        state.search = "error".to_string();
        assert_eq!(visible_count(&state, &snap), 1);
    }

    #[test]
    fn visible_is_capped_to_newest_entries() {
        let entries: Vec<LogEntry> = (0..1200)
            .map(|i| entry(LogLevel::Info, i as i64 + 1, &format!("line-{i}")))
            .collect();
        let snap = snapshot(entries);
        let state = State::default();
        let shown = visible(&state, &snap);
        assert_eq!(shown.len(), MAX_DISPLAY);
        assert_eq!(shown.first().unwrap().text, "line-200");
        assert_eq!(shown.last().unwrap().text, "line-1199");
        assert_eq!(visible_count(&state, &snap), MAX_DISPLAY);
    }

    #[test]
    fn paused_source_uses_frozen_buffer() {
        let snap = snapshot(vec![
            entry(LogLevel::Info, 1, "live-1"),
            entry(LogLevel::Info, 2, "live-2"),
        ]);
        let mut state = State::default();
        state.paused = true;
        state.frozen = Some(vec![entry(LogLevel::Info, 1, "frozen-1")]);
        let texts: Vec<&str> = visible(&state, &snap).iter().map(|e| e.text.as_str()).collect();
        assert_eq!(texts, vec!["frozen-1"]);
        // Resuming returns to the live buffer.
        state.paused = false;
        state.frozen = None;
        let texts: Vec<&str> = visible(&state, &snap).iter().map(|e| e.text.as_str()).collect();
        assert_eq!(texts, vec!["live-1", "live-2"]);
    }

    #[test]
    fn copy_text_formats_clock_tag_and_message() {
        let snap = snapshot(vec![
            entry(LogLevel::Info, 1_700_000_000_000, "hello"),
            entry(LogLevel::Error, 1_700_000_001_000, "boom"),
        ]);
        let state = State::default();
        let (text, n) = copy_text(&state, &snap);
        assert_eq!(n, 2);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].starts_with(&format_clock(1_700_000_000_000)));
        assert!(lines[0].contains(" INFO  hello"));
        assert!(lines[1].contains("ERROR boom"));
    }

    #[test]
    fn subtitle_variants() {
        assert_eq!(subtitle_text(Lang::Zh, false, false, false, 3, 3), "3 条日志 · 实时更新");
        assert_eq!(subtitle_text(Lang::En, false, false, false, 1, 1), "1 entry · live");
        assert_eq!(subtitle_text(Lang::En, false, false, false, 3, 3), "3 entries · live");
        assert_eq!(
            subtitle_text(Lang::Zh, false, true, false, 2, 5),
            "显示 2 / 共 5 条日志 · 实时更新"
        );
        assert_eq!(
            subtitle_text(Lang::En, true, true, false, 2, 5),
            "Paused · showing 2 of 5"
        );
        assert_eq!(subtitle_text(Lang::En, false, false, true, 0, 0), "Cleared · waiting for new logs");
        assert_eq!(subtitle_text(Lang::Zh, false, false, true, 0, 0), "已清空 · 等待新日志");
    }

    #[test]
    fn empty_copy_distinguishes_cleared_and_filtered() {
        let (_, title, _) = empty_copy(Lang::En, 0, 0, false, true);
        assert_eq!(title, "No logs yet");
        let (_, title, _) = empty_copy(Lang::En, 0, 123, false, true);
        assert_eq!(title, "Logs cleared");
        let (_, title, _) = empty_copy(Lang::En, 4, 0, true, true);
        assert_eq!(title, "No matching logs");
        let (_, title, hint) = empty_copy(Lang::En, 4, 0, false, false);
        assert_eq!(title, "No matching logs");
        assert!(hint.contains("at least one"));
    }
}
