//! Requests page: live connections and the DNS query log.
//!
//! Fixed-height layout: a header with the Connections / DNS segmented control,
//! a per-tab toolbar, and a list that owns its own vertical scroll area.
//! Connection and DNS rows are compact two-line cards painted directly for
//! crisp sizing; interactive widgets (toolbar buttons, the per-row close icon,
//! modal content) are regular egui widgets layered on top. Clicking a row opens
//! a detail modal with every field the core reported.

use std::time::Duration;

use chrono::TimeZone;
use eframe::egui::{
    self, Align, Align2, Color32, CursorIcon, FontId, Layout, Pos2, Rect, RichText, Sense, Stroke,
    StrokeKind, Ui, UiBuilder, pos2, vec2,
};
use egui_phosphor::regular as ic;
use flclash_core::model::{ConnectionInfo, DnsEntry, EngineSnapshot, Lang};

use crate::app::PageCtx;
use crate::components::{self, BadgeTone};
use crate::i18n::{is_zh, tr};
use crate::theme::Palette;

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

/// Which tab of the Requests page is showing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum RequestsTab {
    #[default]
    Connections,
    Dns,
}

/// A copy of the live connection list captured while the list is paused.
#[derive(Default)]
struct Frozen {
    connections: Vec<ConnectionInfo>,
    open: u64,
    up: u64,
    down: u64,
}

impl Frozen {
    fn capture(snapshot: &EngineSnapshot) -> Self {
        let connections: Vec<ConnectionInfo> = snapshot
            .connections
            .iter()
            .take(LIST_CAP)
            .cloned()
            .collect();
        Self {
            open: snapshot.conn_stats.open.max(connections.len() as u64),
            up: connections.iter().map(|c| c.upload).sum(),
            down: connections.iter().map(|c| c.download).sum(),
            connections,
        }
    }
}

/// Page state persisted across frames. `tab` is the public hook the shell and
/// demo automation use to select a tab.
#[derive(Default)]
pub struct State {
    /// Active tab (Connections by default).
    pub tab: RequestsTab,
    /// Connections search text (also settable by demo automation).
    pub search: String,
    /// Freeze the list; the frozen copy is captured lazily on the next frame.
    pub paused: bool,
    frozen: Option<Frozen>,
    /// Connection id whose detail modal is open (`None` = closed).
    pub selected_conn: Option<u64>,
    /// Close-all confirmation modal visibility.
    pub confirm_close_all: bool,
    /// DNS search text.
    pub dns_search: String,
    /// DNS entry id whose detail modal is open (`None` = closed).
    pub selected_dns: Option<u64>,
}

impl State {
    /// Remove a just-closed connection from the paused copy so the frozen list
    /// stays truthful; the live list updates itself from the next snapshot.
    fn remove_conn(&mut self, id: u64) {
        if self.paused {
            if let Some(f) = self.frozen.as_mut() {
                let before = f.connections.len();
                f.connections.retain(|c| c.id != id);
                if f.connections.len() != before {
                    f.up = f.connections.iter().map(|c| c.upload).sum();
                    f.down = f.connections.iter().map(|c| c.download).sum();
                    f.open = f
                        .open
                        .saturating_sub(1)
                        .max(f.connections.len() as u64);
                }
            }
        }
        if self.selected_conn == Some(id) {
            self.selected_conn = None;
        }
    }
}

// ---------------------------------------------------------------------------
// Layout constants
// ---------------------------------------------------------------------------

const LIST_CAP: usize = 500;
const ROW_H: f32 = 60.0;
const DNS_ROW_H: f32 = 56.0;
const LIST_GAP: f32 = 8.0;
const CARD_RADIUS: f32 = 12.0;
const SEARCH_W: f32 = 236.0;
const PAD_X: f32 = 14.0;
const CLOSE_BTN: f32 = 32.0;
/// Horizontal space reserved at the right edge of a connection row for the
/// per-row close button (right margin 8 + button 32 + gap 8).
const CLOSE_RESERVE: f32 = 48.0;
const DETAIL_LABEL_W: f32 = 116.0;
const REPAINT: Duration = Duration::from_millis(500);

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

    // Capture the frozen list lazily too, so a pause set from outside (e.g. a
    // demo step) still shows a stable list.
    if state.paused && state.frozen.is_none() {
        state.frozen = Some(Frozen::capture(&snapshot));
    }

    let subtitle = match state.tab {
        RequestsTab::Connections => {
            let open = open_count(&snapshot, state);
            if is_zh(lang) {
                format!("{open} 个活动连接 · 实时更新")
            } else {
                format!(
                    "{open} active connection{} · live updates",
                    if open == 1 { "" } else { "s" }
                )
            }
        }
        RequestsTab::Dns => {
            let n = snapshot.dns_entries.len();
            if is_zh(lang) {
                format!("最近 {n} 条 DNS 查询")
            } else {
                format!("{n} recent DNS queries")
            }
        }
    };

    components::page_header(
        ui,
        tr(lang, "请求", "Requests"),
        Some(&subtitle),
        |ui| {
            if let Some(tab) = components::segmented(
                ui,
                "requests-tabs",
                &[
                    (RequestsTab::Connections, tr(lang, "连接", "Connections")),
                    (RequestsTab::Dns, "DNS"),
                ],
                state.tab,
            ) {
                state.tab = tab;
            }
        },
    );
    ui.add_space(14.0);

    match state.tab {
        RequestsTab::Connections => connections_tab(ui, cx, state, &pal, &snapshot, lang, now_ms),
        RequestsTab::Dns => dns_tab(ui, cx, state, &pal, &snapshot, lang),
    }

    ui.ctx().request_repaint_after(REPAINT);
}

fn open_count(snapshot: &EngineSnapshot, state: &State) -> u64 {
    if state.paused {
        state.frozen.as_ref().map(|f| f.open).unwrap_or(0)
    } else {
        snapshot
            .conn_stats
            .open
            .max(snapshot.connections.len() as u64)
    }
}

// ---------------------------------------------------------------------------
// Connections tab
// ---------------------------------------------------------------------------

#[derive(Default)]
struct RowHit {
    row: bool,
    close: bool,
}

fn connections_tab(
    ui: &mut Ui,
    cx: &mut PageCtx,
    state: &mut State,
    pal: &Palette,
    snapshot: &EngineSnapshot,
    lang: Lang,
    now_ms: i64,
) {
    // --- Toolbar ----------------------------------------------------------
    ui.horizontal(|ui| {
        let (icon, label) = if state.paused {
            (ic::PLAY, tr(lang, "继续", "Resume"))
        } else {
            (ic::PAUSE, tr(lang, "暂停", "Pause"))
        };
        if components::tonal_button(ui, label, Some(icon)).clicked() {
            if state.paused {
                state.paused = false;
                state.frozen = None;
            } else {
                state.paused = true;
                state.frozen = Some(Frozen::capture(snapshot));
            }
        }
        ui.add_space(4.0);
        let open = open_count(snapshot, state);
        let close_all =
            components::outlined_button(ui, tr(lang, "全部关闭", "Close all"), Some(ic::PROHIBIT));
        if close_all.clicked() && open > 0 {
            state.confirm_close_all = true;
        }
        if open == 0 {
            let _ = close_all.on_hover_text(tr(
                lang,
                "当前没有活动连接",
                "No active connections",
            ));
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            components::search_input(
                ui,
                "requests-conn-search",
                &mut state.search,
                tr(
                    lang,
                    "搜索主机、进程或规则…",
                    "Host, process, rule…",
                ),
                SEARCH_W,
            );
        });
    });

    ui.add_space(8.0);

    // --- Stats line -------------------------------------------------------
    let (open, up, down) = if state.paused {
        state
            .frozen
            .as_ref()
            .map(|f| (f.open, f.up, f.down))
            .unwrap_or((0, 0, 0))
    } else {
        let up = snapshot.connections.iter().map(|c| c.upload).sum::<u64>();
        let down = snapshot.connections.iter().map(|c| c.download).sum::<u64>();
        (open_count(snapshot, state), up, down)
    };
    stats_row(ui, pal, lang, open, up, down, state.paused);
    ui.add_space(10.0);

    // --- List -------------------------------------------------------------
    let (close_one, open_detail) = {
        let conns: &[ConnectionInfo] = if state.paused {
            state
                .frozen
                .as_ref()
                .map(|f| f.connections.as_slice())
                .unwrap_or(&[])
        } else {
            &snapshot.connections
        };
        let query = state.search.trim().to_lowercase();
        let visible: Vec<&ConnectionInfo> = conns
            .iter()
            .filter(|c| query.is_empty() || conn_matches(c, &query))
            .take(LIST_CAP)
            .collect();

        let mut close_one: Option<u64> = None;
        let mut open_detail: Option<u64> = None;

        egui::ScrollArea::vertical()
            .id_salt("requests-conn-scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                ui.set_width(ui.available_width());
                if visible.is_empty() {
                    let pre = ((ui.available_height() - 170.0) * 0.38).clamp(24.0, 160.0);
                    ui.add_space(pre);
                    if query.is_empty() {
                        components::empty_state(
                            ui,
                            ic::PLUGS_CONNECTED,
                            tr(lang, "暂无活动连接", "No active connections"),
                            tr(
                                lang,
                                "代理运行且有流量通过时，连接会实时出现在这里",
                                "Connections appear here in real time while the proxy is running",
                            ),
                        );
                    } else {
                        components::empty_state(
                            ui,
                            ic::MAGNIFYING_GLASS,
                            tr(lang, "没有匹配的连接", "No matching connections"),
                            tr(lang, "尝试更换搜索关键词", "Try a different search term"),
                        );
                    }
                } else {
                    for (i, conn) in visible.iter().enumerate() {
                        if i > 0 {
                            ui.add_space(LIST_GAP);
                        }
                        let hit = connection_row(ui, pal, lang, conn, now_ms);
                        if hit.close {
                            close_one = Some(conn.id);
                        } else if hit.row {
                            open_detail = Some(conn.id);
                        }
                    }
                    ui.add_space(8.0);
                }
            });

        (close_one, open_detail)
    };

    if let Some(id) = close_one {
        cx.engine.close_connection(id);
        state.remove_conn(id);
    }
    if let Some(id) = open_detail {
        state.selected_conn = Some(id);
    }

    // --- Close-all confirmation -------------------------------------------
    if state.confirm_close_all {
        let count = open_count(snapshot, state);
        let title = tr(lang, "关闭全部连接", "Close all connections");
        let message = if is_zh(lang) {
            format!("将断开当前全部 {count} 个活动连接，确定继续吗？")
        } else {
            format!("This will close all {count} active connections. Continue?")
        };
        let mut open = true;
        let confirmed = components::confirm_dialog(
            ui.ctx(),
            "requests-close-all",
            &mut open,
            title,
            &message,
            tr(lang, "全部关闭", "Close all"),
            true,
        );
        if confirmed {
            cx.engine.close_all_connections();
            state.selected_conn = None;
            if state.paused {
                state.frozen = Some(Frozen::default());
            }
        }
        state.confirm_close_all = open && !confirmed;
    }

    // --- Detail modal -----------------------------------------------------
    if let Some(id) = state.selected_conn {
        let conn = find_conn(state, snapshot, id).cloned();
        match conn {
            None => state.selected_conn = None,
            Some(conn) => {
                let mut close_clicked = false;
                let mut dismissed = false;
                let m = components::modal(
                    ui.ctx(),
                    "requests-conn-detail",
                    tr(lang, "连接详情", "Connection details"),
                    700.0,
                    |ui| {
                        conn_detail_modal(
                            ui,
                            pal,
                            lang,
                            &conn,
                            now_ms,
                            &mut close_clicked,
                            &mut dismissed,
                        );
                    },
                );
                if close_clicked {
                    cx.engine.close_connection(id);
                    state.remove_conn(id);
                } else if dismissed || !m.open || m.close_requested {
                    state.selected_conn = None;
                }
            }
        }
    }
}

fn find_conn<'a>(
    state: &'a State,
    snapshot: &'a EngineSnapshot,
    id: u64,
) -> Option<&'a ConnectionInfo> {
    if state.paused {
        state
            .frozen
            .as_ref()
            .and_then(|f| f.connections.iter().find(|c| c.id == id))
    } else {
        snapshot.connections.iter().find(|c| c.id == id)
    }
}

fn stats_row(
    ui: &mut Ui,
    pal: &Palette,
    lang: Lang,
    open: u64,
    up: u64,
    down: u64,
    paused: bool,
) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::hover());
    let cy = rect.center().y;
    let mut x = rect.left();
    x += stat_pill(
        ui,
        pal,
        x,
        cy,
        ic::PLUGS_CONNECTED,
        tr(lang, "活动连接", "Active"),
        &open.to_string(),
        pal.primary,
    );
    x += 8.0;
    x += stat_pill(
        ui,
        pal,
        x,
        cy,
        ic::ARROW_UP,
        tr(lang, "上传", "Upload"),
        &components::format_bytes(up),
        pal.chart_up,
    );
    x += 8.0;
    stat_pill(
        ui,
        pal,
        x,
        cy,
        ic::ARROW_DOWN,
        tr(lang, "下载", "Download"),
        &components::format_bytes(down),
        pal.chart_down,
    );

    let (dot, text) = if paused {
        (
            pal.warning,
            tr(lang, "已暂停 · 列表已冻结", "Paused · list frozen"),
        )
    } else {
        (pal.success, tr(lang, "实时更新", "Live"))
    };
    let font = FontId::proportional(11.0);
    let w = text_w(ui, text, &font);
    let tx = rect.right() - w;
    ui.painter().circle_filled(pos2(tx - 9.0, cy), 3.0, dot);
    ui.painter().text(
        pos2(tx, cy),
        Align2::LEFT_CENTER,
        text,
        font,
        pal.on_surface_variant,
    );
}

fn stat_pill(
    ui: &Ui,
    pal: &Palette,
    x: f32,
    cy: f32,
    icon: &str,
    label: &str,
    value: &str,
    tone: Color32,
) -> f32 {
    let icon_font = FontId::proportional(12.0);
    let label_font = FontId::proportional(11.0);
    let value_font = FontId::proportional(11.5);
    let icon_w = text_w(ui, icon, &icon_font);
    let label_w = text_w(ui, label, &label_font);
    let value_w = text_w(ui, value, &value_font);
    let pad = 10.0;
    let w = pad + icon_w + 4.0 + label_w + 5.0 + value_w + pad;
    let pill_rect = Rect::from_min_size(pos2(x, cy - 13.0), vec2(w, 26.0));
    ui.painter().rect_filled(pill_rect, 13.0, pal.card);
    let mut tx = x + pad;
    paint_text(ui, pos2(tx, cy), icon, &icon_font, tone);
    tx += icon_w + 4.0;
    paint_text(ui, pos2(tx, cy), label, &label_font, pal.on_surface_variant);
    tx += label_w + 5.0;
    paint_text(ui, pos2(tx, cy), value, &value_font, pal.on_surface);
    w
}

fn connection_row(
    ui: &mut Ui,
    pal: &Palette,
    lang: Lang,
    conn: &ConnectionInfo,
    now_ms: i64,
) -> RowHit {
    let width = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(vec2(width, ROW_H), Sense::click());
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    let hovered = resp.hovered();

    let bg = if hovered {
        mix(pal.card, pal.on_surface, 0.055)
    } else {
        pal.card
    };
    let stroke_c = if hovered {
        mix(pal.card, pal.primary, 0.45)
    } else {
        pal.outline_variant
    };
    ui.painter().rect_filled(rect, CARD_RADIUS, bg);
    ui.painter().rect_stroke(
        rect,
        CARD_RADIUS,
        Stroke::new(1.0, stroke_c),
        StrokeKind::Inside,
    );

    let left = rect.left() + PAD_X;
    let content_right = rect.right() - CLOSE_RESERVE;
    let line1_y = rect.top() + 21.0;
    let line2_y = rect.top() + 40.0;

    // Network pill.
    let net = net_label(conn);
    let net_color = net_tone(&net, pal);
    let pill_font = FontId::proportional(10.0);
    let pill_w = pill(
        ui,
        left,
        rect.center().y,
        &net,
        &pill_font,
        mix(bg, net_color, 0.18),
        net_color,
        20.0,
        7.0,
        6.0,
    );
    let text_x = left + pill_w + 12.0;

    // Right block: upload / download on line 1, duration on line 2.
    let size_font = FontId::proportional(11.5);
    let up_text = format!("↑ {}", components::format_bytes(conn.upload));
    let down_text = format!("↓ {}", components::format_bytes(conn.download));
    let up_w = text_w(ui, &up_text, &size_font);
    let down_w = text_w(ui, &down_text, &size_font);
    let sizes_w = up_w + 10.0 + down_w;
    let sizes_left = content_right - sizes_w;
    paint_text(
        ui,
        pos2(sizes_left, line1_y),
        &up_text,
        &size_font,
        pal.chart_up,
    );
    paint_text(
        ui,
        pos2(sizes_left + up_w + 10.0, line1_y),
        &down_text,
        &size_font,
        pal.chart_down,
    );
    let dur_font = FontId::proportional(11.0);
    let dur_text = components::format_duration(conn.duration_secs(now_ms));
    let dur_w = text_w(ui, &dur_text, &dur_font);
    paint_text_right(
        ui,
        content_right,
        line2_y,
        &dur_text,
        &dur_font,
        pal.on_surface_variant,
    );

    // Line 1: destination.
    let dest_font = FontId::proportional(13.5);
    let dest = destination_label(conn);
    let dest_max = (sizes_left - 14.0 - text_x).max(60.0);
    let dest = ellipsize(ui, &dest, &dest_font, dest_max);
    paint_text(ui, pos2(text_x, line1_y), &dest, &dest_font, pal.on_surface);

    // Line 2: process · rule · chains.
    let sub_font = FontId::proportional(11.5);
    let summary = conn_summary(conn);
    let sub_max = (content_right - dur_w - 14.0 - text_x).max(60.0);
    let summary = ellipsize(ui, &summary, &sub_font, sub_max);
    paint_text(
        ui,
        pos2(text_x, line2_y),
        &summary,
        &sub_font,
        pal.on_surface_variant,
    );

    // Per-row close button, layered above the row surface.
    let btn_rect = Rect::from_min_size(
        pos2(
            rect.right() - 8.0 - CLOSE_BTN,
            rect.center().y - CLOSE_BTN * 0.5,
        ),
        vec2(CLOSE_BTN, CLOSE_BTN),
    );
    let mut hit = RowHit::default();
    ui.scope_builder(
        UiBuilder::new()
            .max_rect(btn_rect)
            .layout(Layout::centered_and_justified(egui::Direction::TopDown)),
        |ui| {
            ui.set_clip_rect(ui.clip_rect().intersect(rect));
            if components::icon_button(
                ui,
                ic::X,
                tr(lang, "关闭连接", "Close connection"),
            )
            .clicked()
            {
                hit.close = true;
            }
        },
    );
    if hit.close {
        return hit;
    }
    let pointer_on_close = ui
        .ctx()
        .pointer_latest_pos()
        .map(|p| btn_rect.contains(p))
        .unwrap_or(false);
    if resp.clicked() && !pointer_on_close {
        hit.row = true;
    }
    hit
}

fn conn_detail_modal(
    ui: &mut Ui,
    pal: &Palette,
    lang: Lang,
    conn: &ConnectionInfo,
    now_ms: i64,
    close_clicked: &mut bool,
    dismissed: &mut bool,
) {
    let net = net_label(conn);
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(destination_label(conn))
                .size(16.0)
                .strong()
                .color(pal.on_surface),
        );
        components::badge(ui, &net, net_badge_tone(&net));
        if !conn.rule.trim().is_empty() {
            let label = format!("{} {}", tr(lang, "规则", "Rule"), conn.rule.trim());
            components::badge(ui, &label, BadgeTone::Neutral);
        }
    });
    ui.add_space(10.0);

    let rows = conn_detail_rows(conn, lang, now_ms);
    // Each row is an 18px line followed by a 7px gap. Size the viewport to a
    // whole number of rows (plus a 4px pad) so a scrollable list never cuts a
    // field in half at rest; when every row fits above the footer, the modal
    // simply grows and no scrollbar appears.
    const DETAIL_ROW_H: f32 = 18.0;
    const DETAIL_ROW_GAP: f32 = 7.0;
    const DETAIL_PITCH: f32 = DETAIL_ROW_H + DETAIL_ROW_GAP;
    let needed = (rows.len() as f32 * DETAIL_PITCH - DETAIL_ROW_GAP).max(0.0);
    let avail = (ui.ctx().content_rect().height() - 260.0).clamp(150.0, 640.0);
    let scroll_h = if needed <= avail {
        needed
    } else {
        let fit = (((avail + DETAIL_ROW_GAP - 4.0) / DETAIL_PITCH).floor() as usize).max(1);
        fit as f32 * DETAIL_PITCH - DETAIL_ROW_GAP + 4.0
    };
    // Fixed-height child UI keeps the viewport at exactly `scroll_h`: inside a
    // self-sizing modal `available_height` is not reliable, and a scroll area
    // clamped to it could never let the dialog grow to fit all rows.
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), scroll_h),
        Layout::top_down(Align::Min),
        |ui| {
            egui::ScrollArea::vertical()
                .id_salt("requests-conn-detail-scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing = vec2(0.0, DETAIL_ROW_GAP);
                    ui.set_width(ui.available_width());
                    for (label, value, mono) in &rows {
                        detail_row(ui, pal, label, value, *mono);
                    }
                });
        },
    );

    ui.add_space(14.0);
    let (divider, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(divider, 0.0, pal.outline_variant);
    ui.add_space(10.0);
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        if components::danger_button(
            ui,
            tr(lang, "关闭连接", "Close connection"),
            Some(ic::X),
        )
        .clicked()
        {
            *close_clicked = true;
        }
        if components::text_button(ui, tr(lang, "关闭", "Close"), None).clicked() {
            *dismissed = true;
        }
    });
}

fn conn_detail_rows(conn: &ConnectionInfo, lang: Lang, now_ms: i64) -> Vec<(&'static str, String, bool)> {
    let mut rows: Vec<(&'static str, String, bool)> = Vec::new();
    rows.push((
        tr(lang, "连接 ID", "Connection ID"),
        conn.id.to_string(),
        true,
    ));
    rows.push((
        tr(lang, "开始时间", "Started"),
        format_start(conn.start),
        false,
    ));
    rows.push((tr(lang, "网络", "Network"), net_label(conn), true));
    rows.push((
        tr(lang, "来源", "Source"),
        endpoint(&conn.source_ip, conn.source_port),
        true,
    ));
    rows.push((
        tr(lang, "目标", "Destination"),
        destination_label(conn),
        false,
    ));
    if let Some(ip) = non_empty(&conn.destination_ip) {
        rows.push((tr(lang, "目标 IP", "Destination IP"), ip, true));
    }
    if let Some(h) = non_empty(&conn.host) {
        rows.push((tr(lang, "主机", "Host"), h, false));
    }
    if let Some(s) = non_empty(&conn.sniff_host) {
        rows.push((tr(lang, "嗅探主机", "Sniffed host"), s, false));
    }
    if let Some(r) = non_empty(&conn.remote_destination) {
        rows.push((tr(lang, "远程目标", "Remote destination"), r, true));
    }
    let inbound = inbound_label(conn);
    if !inbound.is_empty() {
        rows.push((tr(lang, "入站", "Inbound"), inbound, false));
    }
    if let Some(m) = non_empty(&conn.dns_mode) {
        rows.push((tr(lang, "DNS 模式", "DNS mode"), m, true));
    }
    let process = process_label(conn);
    if !process.is_empty() {
        rows.push((tr(lang, "进程", "Process"), process, false));
    }
    if let Some(uid) = conn.uid {
        rows.push((tr(lang, "用户 ID", "User ID"), uid.to_string(), true));
    }
    if let Some(g) = non_empty(&conn.source_geo_ip) {
        rows.push((tr(lang, "来源地区", "Source region"), g, false));
    }
    if let Some(g) = non_empty(&conn.destination_geo_ip) {
        rows.push((tr(lang, "目标地区", "Destination region"), g, false));
    }
    if let Some(a) = non_empty(&conn.source_asn) {
        rows.push((tr(lang, "来源 ASN", "Source ASN"), a, false));
    }
    if let Some(a) = non_empty(&conn.destination_asn) {
        rows.push((tr(lang, "目标 ASN", "Destination ASN"), a, false));
    }
    if !conn.rule.trim().is_empty() {
        rows.push((
            tr(lang, "规则", "Rule"),
            conn.rule.trim().to_string(),
            false,
        ));
    }
    if !conn.rule_payload.trim().is_empty() {
        rows.push((
            tr(lang, "规则内容", "Rule payload"),
            conn.rule_payload.trim().to_string(),
            true,
        ));
    }
    if let Some(i) = conn.rule_index {
        rows.push((tr(lang, "规则索引", "Rule index"), i.to_string(), true));
    }
    if let Some(r) = non_empty(&conn.rematch_name) {
        rows.push((tr(lang, "重匹配", "Rematch"), r, false));
    }
    if !conn.special_rules.is_empty() {
        rows.push((
            tr(lang, "特殊规则", "Special rules"),
            conn.special_rules.join(", "),
            false,
        ));
    }
    if let Some(p) = non_empty(&conn.special_proxy) {
        rows.push((tr(lang, "特殊代理", "Special proxy"), p, false));
    }
    rows.push((
        tr(lang, "MITM", "MITM"),
        mitm_label(conn, lang),
        false,
    ));
    if !conn.chains.is_empty() {
        rows.push((
            tr(lang, "代理链（出口在前）", "Chains (exit first)"),
            conn.chains.join(" › "),
            false,
        ));
    }
    if !conn.provider_chains.is_empty() {
        let chains = conn
            .provider_chains
            .iter()
            .map(|c| c.join(" › "))
            .collect::<Vec<_>>()
            .join("  |  ");
        rows.push((tr(lang, "提供者链", "Provider chains"), chains, false));
    }
    rows.push((
        tr(lang, "上传", "Upload"),
        components::format_bytes(conn.upload),
        false,
    ));
    rows.push((
        tr(lang, "下载", "Download"),
        components::format_bytes(conn.download),
        false,
    ));
    rows.push((
        tr(lang, "总计", "Total"),
        components::format_bytes(conn.total_bytes()),
        false,
    ));
    rows.push((
        tr(lang, "耗时", "Duration"),
        components::format_duration(conn.duration_secs(now_ms)),
        false,
    ));
    if let Some(f) = non_empty(&conn.failure) {
        rows.push((tr(lang, "失败原因", "Failure"), f, false));
    }
    if let Some(t) = &conn.timing {
        let json = serde_json::to_string(t).unwrap_or_else(|_| t.to_string());
        rows.push((
            tr(lang, "时间信息", "Timing"),
            truncate_chars(&json, 400),
            true,
        ));
    }
    if !conn.dns_queries.is_empty() {
        let ids = conn
            .dns_queries
            .iter()
            .map(|q| q.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        rows.push((tr(lang, "关联 DNS 查询", "DNS queries"), ids, true));
    }
    rows
}

// ---------------------------------------------------------------------------
// DNS tab
// ---------------------------------------------------------------------------

fn dns_tab(
    ui: &mut Ui,
    cx: &mut PageCtx,
    state: &mut State,
    pal: &Palette,
    snapshot: &EngineSnapshot,
    lang: Lang,
) {
    // --- Toolbar ----------------------------------------------------------
    ui.horizontal(|ui| {
        if components::outlined_button(ui, tr(lang, "清空缓存", "Clear cache"), Some(ic::BROOM))
            .clicked()
        {
            cx.engine.clear_dns_cache();
        }
        ui.add_space(4.0);
        if components::outlined_button(
            ui,
            tr(lang, "刷新 Fake-IP", "Flush fake-IP"),
            Some(ic::ARROWS_CLOCKWISE),
        )
        .clicked()
        {
            cx.engine.flush_fake_ip();
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            components::search_input(
                ui,
                "requests-dns-search",
                &mut state.dns_search,
                tr(
                    lang,
                    "搜索域名、类型或上游…",
                    "Domain or upstream…",
                ),
                SEARCH_W,
            );
        });
    });
    ui.add_space(10.0);

    let (open_detail, close_detail) = {
        let query = state.dns_search.trim().to_lowercase();
        // The engine appends new queries; show newest first.
        let visible: Vec<&DnsEntry> = snapshot
            .dns_entries
            .iter()
            .rev()
            .filter(|e| query.is_empty() || dns_matches(e, &query))
            .take(LIST_CAP)
            .collect();

        let mut open_detail: Option<u64> = None;
        let mut close_detail: Option<u64> = None;
        egui::ScrollArea::vertical()
            .id_salt("requests-dns-scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                ui.set_width(ui.available_width());
                if visible.is_empty() {
                    let pre = ((ui.available_height() - 170.0) * 0.38).clamp(24.0, 160.0);
                    ui.add_space(pre);
                    if query.is_empty() {
                        components::empty_state(
                            ui,
                            ic::GLOBE,
                            tr(lang, "暂无 DNS 查询", "No DNS queries yet"),
                            tr(
                                lang,
                                "核心解析域名后，查询记录会实时出现在这里",
                                "DNS queries appear here in real time once the core resolves domains",
                            ),
                        );
                    } else {
                        components::empty_state(
                            ui,
                            ic::MAGNIFYING_GLASS,
                            tr(lang, "没有匹配的 DNS 查询", "No matching DNS queries"),
                            tr(lang, "尝试更换搜索关键词", "Try a different search term"),
                        );
                    }
                } else {
                    for (i, entry) in visible.iter().enumerate() {
                        if i > 0 {
                            ui.add_space(LIST_GAP);
                        }
                        if dns_row(ui, pal, lang, entry) {
                            open_detail = Some(entry.id);
                        }
                    }
                    ui.add_space(8.0);
                }
            });
        let _ = &mut close_detail;
        (open_detail, close_detail)
    };
    let _ = close_detail;
    if let Some(id) = open_detail {
        state.selected_dns = Some(id);
    }

    // --- Detail modal -----------------------------------------------------
    if let Some(id) = state.selected_dns {
        let entry = snapshot.dns_entries.iter().find(|e| e.id == id).cloned();
        match entry {
            None => state.selected_dns = None,
            Some(entry) => {
                let mut dismissed = false;
                let m = components::modal(
                    ui.ctx(),
                    "requests-dns-detail",
                    tr(lang, "DNS 查询详情", "DNS query details"),
                    580.0,
                    |ui| dns_detail_modal(ui, pal, lang, &entry, &mut dismissed),
                );
                if dismissed || !m.open || m.close_requested {
                    state.selected_dns = None;
                }
            }
        }
    }
}

fn dns_row(ui: &mut Ui, pal: &Palette, lang: Lang, entry: &DnsEntry) -> bool {
    let width = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(vec2(width, DNS_ROW_H), Sense::click());
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    let hovered = resp.hovered();

    let bg = if hovered {
        mix(pal.card, pal.on_surface, 0.055)
    } else {
        pal.card
    };
    let stroke_c = if hovered {
        mix(pal.card, pal.primary, 0.45)
    } else {
        pal.outline_variant
    };
    ui.painter().rect_filled(rect, CARD_RADIUS, bg);
    ui.painter().rect_stroke(
        rect,
        CARD_RADIUS,
        Stroke::new(1.0, stroke_c),
        StrokeKind::Inside,
    );

    let left = rect.left() + PAD_X;
    let content_right = rect.right() - PAD_X;
    let line1_y = rect.top() + 20.0;
    let line2_y = rect.top() + 39.0;

    // --- Right block line 1: delay + time ---------------------------------
    let time_font = FontId::proportional(11.0);
    let delay_font = FontId::proportional(11.5);
    let time_text = format_clock(entry.time);
    let time_w = text_w(ui, &time_text, &time_font);
    paint_text_right(
        ui,
        content_right,
        line1_y,
        &time_text,
        &time_font,
        pal.on_surface_variant,
    );
    let mut right1_left = content_right - time_w - 12.0;
    if let Some((dtext, dcolor)) = delay_style(entry.delay, entry.error.as_deref(), lang, pal) {
        let dw = text_w(ui, &dtext, &delay_font);
        paint_text_right(ui, right1_left, line1_y, &dtext, &delay_font, dcolor);
        right1_left -= dw + 10.0;
    }

    // --- Line 1: domain + pills -------------------------------------------
    let pill_font = FontId::proportional(10.0);
    let qtype: String = entry.qtype.trim().to_ascii_uppercase().chars().take(8).collect();
    let (init_label, init_color) = initiator_style(&entry.initiator, lang, pal);
    let cached_text = tr(lang, "缓存", "Cached");
    let mut pills_w = 0.0;
    if !qtype.is_empty() {
        pills_w += pill_width(ui, &qtype, &pill_font, 6.0) + 6.0;
    }
    pills_w += pill_width(ui, init_label, &pill_font, 6.0) + 6.0;
    if entry.cached {
        pills_w += pill_width(ui, cached_text, &pill_font, 6.0);
    }
    let left_max = (right1_left - 14.0) - left;
    let domain_font = FontId::proportional(13.5);
    let domain_max = (left_max - pills_w - 10.0).max(80.0);
    let domain = ellipsize(ui, &entry.domain, &domain_font, domain_max);
    let mut x = left + paint_text(ui, pos2(left, line1_y), &domain, &domain_font, pal.on_surface) + 10.0;
    if !qtype.is_empty() {
        x += pill(
            ui,
            x,
            line1_y,
            &qtype,
            &pill_font,
            mix(bg, pal.on_surface_variant, 0.14),
            pal.on_surface_variant,
            18.0,
            6.0,
            5.0,
        ) + 6.0;
    }
    x += pill(
        ui,
        x,
        line1_y,
        init_label,
        &pill_font,
        mix(bg, init_color, 0.16),
        init_color,
        18.0,
        6.0,
        5.0,
    ) + 6.0;
    if entry.cached {
        pill(
            ui,
            x,
            line1_y,
            cached_text,
            &pill_font,
            mix(bg, pal.success, 0.16),
            pal.success,
            18.0,
            6.0,
            5.0,
        );
    }

    // --- Line 2 right: error / non-NOERROR rcode --------------------------
    let error_text = entry
        .error
        .as_deref()
        .map(str::trim)
        .unwrap_or("");
    let status: Option<(String, Color32)> = if !error_text.is_empty() {
        Some((error_text.to_string(), pal.error))
    } else if let Some(rc) = entry
        .rcode
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("NOERROR"))
    {
        Some((rc.to_string(), pal.warning))
    } else {
        None
    };
    let status_font = FontId::proportional(11.0);
    let mut right2_left = content_right;
    if let Some((text, color)) = &status {
        let clipped = ellipsize(ui, text, &status_font, 160.0);
        let w = paint_text_right(ui, content_right, line2_y, &clipped, &status_font, *color);
        right2_left = content_right - w - 12.0;
    }

    // --- Line 2 left: upstream + answers ----------------------------------
    let up_font = FontId::proportional(11.5);
    let ans_font = FontId::monospace(11.0);
    let body = if !entry.answers.is_empty() {
        entry.answers.join(", ")
    } else {
        String::new()
    };
    let max2 = (right2_left - left).max(40.0);
    let mut x2 = left;
    if let Some(up) = entry
        .upstream
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let up_text = format!("{} {}", ic::GLOBE, up);
        let up_max = if body.is_empty() {
            max2
        } else {
            (max2 * 0.42).max(60.0)
        };
        let up_text = ellipsize(ui, &up_text, &up_font, up_max);
        let w = paint_text(
            ui,
            pos2(x2, line2_y),
            &up_text,
            &up_font,
            pal.on_surface_variant,
        );
        x2 += w + 12.0;
    }
    if !body.is_empty() {
        let avail = (right2_left - x2).max(20.0);
        let body = ellipsize(ui, &body, &ans_font, avail);
        paint_text(ui, pos2(x2, line2_y), &body, &ans_font, pal.on_surface);
    }

    resp.clicked()
}

fn dns_detail_modal(
    ui: &mut Ui,
    pal: &Palette,
    lang: Lang,
    entry: &DnsEntry,
    dismissed: &mut bool,
) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(&entry.domain)
                .size(16.0)
                .strong()
                .color(pal.on_surface),
        );
        if !entry.qtype.trim().is_empty() {
            components::badge(
                ui,
                &entry.qtype.trim().to_ascii_uppercase(),
                BadgeTone::Neutral,
            );
        }
        let (label, _) = initiator_style(&entry.initiator, lang, pal);
        components::badge(ui, label, initiator_badge_tone(&entry.initiator));
        if entry.cached {
            components::badge(ui, tr(lang, "缓存", "Cached"), BadgeTone::Success);
        }
    });
    ui.add_space(10.0);

    let mut rows: Vec<(&'static str, String)> = Vec::new();
    rows.push((tr(lang, "记录 ID", "Record ID"), entry.id.to_string()));
    rows.push((tr(lang, "域名", "Domain"), entry.domain.clone()));
    rows.push((
        tr(lang, "类型", "Type"),
        entry.qtype.trim().to_ascii_uppercase(),
    ));
    rows.push((tr(lang, "发起方", "Initiator"), initiator_style(&entry.initiator, lang, pal).0.to_string()));
    rows.push((
        tr(lang, "上游", "Upstream"),
        entry
            .upstream
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "—".to_string()),
    ));
    rows.push((
        tr(lang, "结果", "Answers"),
        if entry.answers.is_empty() {
            "—".to_string()
        } else {
            entry.answers.join(", ")
        },
    ));
    if let Some(rc) = non_empty(&entry.rcode) {
        rows.push((tr(lang, "状态码", "RCODE"), rc));
    }
    if let Some(err) = non_empty(&entry.error) {
        rows.push((tr(lang, "错误", "Error"), err));
    }
    let delay = if let Some((text, _)) = delay_style(entry.delay, entry.error.as_deref(), lang, pal) {
        text
    } else {
        "—".to_string()
    };
    rows.push((tr(lang, "延迟", "Delay"), delay));
    rows.push((
        tr(lang, "是否缓存", "Cached"),
        if entry.cached {
            tr(lang, "是", "Yes").to_string()
        } else {
            tr(lang, "否", "No").to_string()
        },
    ));
    rows.push((tr(lang, "时间", "Time"), format_start(entry.time)));

    egui::ScrollArea::vertical()
        .id_salt("requests-dns-detail-scroll")
        .max_height(340.0)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing = vec2(0.0, 7.0);
            ui.set_width(ui.available_width());
            for (label, value) in &rows {
                detail_row(ui, pal, label, value, false);
            }
        });

    ui.add_space(12.0);
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        if components::text_button(ui, tr(lang, "关闭", "Close"), None).clicked() {
            *dismissed = true;
        }
    });
}

// ---------------------------------------------------------------------------
// Shared modal helpers
// ---------------------------------------------------------------------------

/// One key/value row of a detail grid: fixed-width muted label, wrapped value.
fn detail_row(ui: &mut Ui, pal: &Palette, label: &str, value: &str, mono: bool) {
    if value.is_empty() {
        return;
    }
    ui.horizontal_top(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(DETAIL_LABEL_W, 18.0), Sense::hover());
        ui.painter().text(
            pos2(rect.left(), rect.center().y),
            Align2::LEFT_CENTER,
            label,
            FontId::proportional(11.5),
            pal.on_surface_variant,
        );
        let font = if mono {
            FontId::monospace(11.5)
        } else {
            FontId::proportional(12.5)
        };
        let color = if mono {
            pal.on_surface_variant
        } else {
            pal.on_surface
        };
        ui.add(egui::Label::new(RichText::new(value).font(font).color(color)).wrap());
    });
}

// ---------------------------------------------------------------------------
// Pure logic
// ---------------------------------------------------------------------------

/// Best destination display: known host, then sniffed host, then the remote
/// destination, then the raw destination IP; the port is appended when known.
fn destination_label(conn: &ConnectionInfo) -> String {
    let host = conn
        .host
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            conn.sniff_host
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });
    if let Some(host) = host {
        return endpoint(host, conn.destination_port);
    }
    if let Some(remote) = conn
        .remote_destination
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return endpoint(remote, conn.destination_port);
    }
    let ip = conn
        .destination_ip
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("—");
    endpoint(ip, conn.destination_port)
}

fn endpoint(host: &str, port: Option<u16>) -> String {
    match port {
        Some(port) if !host.contains(':') => format!("{host}:{port}"),
        _ => host.to_string(),
    }
}

fn net_label(conn: &ConnectionInfo) -> String {
    let raw = conn.network.trim().to_ascii_uppercase();
    if raw.is_empty() {
        "TCP".to_string()
    } else {
        raw.chars().take(6).collect()
    }
}

fn net_tone(net: &str, pal: &Palette) -> Color32 {
    if net == "UDP" || net == "QUIC" {
        pal.warning
    } else {
        pal.primary
    }
}

fn net_badge_tone(net: &str) -> BadgeTone {
    if net == "UDP" || net == "QUIC" {
        BadgeTone::Warning
    } else {
        BadgeTone::Primary
    }
}

/// Row subtitle: process · rule (with short payload) · proxy chain.
fn conn_summary(conn: &ConnectionInfo) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(p) = conn.process_name() {
        parts.push(p);
    }
    let rule = conn.rule.trim();
    if !rule.is_empty() {
        let payload = conn.rule_payload.trim();
        if !payload.is_empty() && payload.chars().count() <= 22 {
            parts.push(format!("{rule} {payload}"));
        } else {
            parts.push(rule.to_string());
        }
    }
    if !conn.chains.is_empty() {
        parts.push(conn.chains.join(" › "));
    }
    if parts.is_empty() {
        "—".to_string()
    } else {
        parts.join("  ·  ")
    }
}

fn conn_matches(conn: &ConnectionInfo, q: &str) -> bool {
    if destination_label(conn).to_lowercase().contains(q) {
        return true;
    }
    if conn
        .process_name()
        .map(|p| p.to_lowercase().contains(q))
        .unwrap_or(false)
    {
        return true;
    }
    let hay = [
        conn.host.as_deref().unwrap_or(""),
        conn.sniff_host.as_deref().unwrap_or(""),
        conn.remote_destination.as_deref().unwrap_or(""),
        conn.destination_ip.as_deref().unwrap_or(""),
        conn.process.as_deref().unwrap_or(""),
        conn.process_path.as_deref().unwrap_or(""),
        conn.rule.as_str(),
        conn.rule_payload.as_str(),
        conn.source_ip.as_str(),
        conn.inbound_type.as_str(),
        conn.inbound_name.as_deref().unwrap_or(""),
        conn.special_proxy.as_deref().unwrap_or(""),
    ];
    if hay.iter().any(|s| s.to_lowercase().contains(q)) {
        return true;
    }
    if conn.chains.iter().any(|c| c.to_lowercase().contains(q)) {
        return true;
    }
    if conn.special_rules.iter().any(|c| c.to_lowercase().contains(q)) {
        return true;
    }
    if conn
        .provider_chains
        .iter()
        .any(|chain| chain.iter().any(|c| c.to_lowercase().contains(q)))
    {
        return true;
    }
    false
}

fn dns_matches(entry: &DnsEntry, q: &str) -> bool {
    if entry.domain.to_lowercase().contains(q) {
        return true;
    }
    let hay = [
        entry.qtype.as_str(),
        entry.initiator.as_str(),
        entry.upstream.as_deref().unwrap_or(""),
        entry.rcode.as_deref().unwrap_or(""),
        entry.error.as_deref().unwrap_or(""),
    ];
    if hay.iter().any(|s| s.to_lowercase().contains(q)) {
        return true;
    }
    entry.answers.iter().any(|a| a.to_lowercase().contains(q))
}

fn initiator_style(initiator: &str, lang: Lang, pal: &Palette) -> (&'static str, Color32) {
    match initiator.trim().to_ascii_lowercase().as_str() {
        "app" => (tr(lang, "应用", "App"), pal.on_surface_variant),
        "rule" => (tr(lang, "规则", "Rule"), pal.warning),
        "direct" => (tr(lang, "直连", "Direct"), pal.success),
        "proxy" => (tr(lang, "代理", "Proxy"), pal.primary),
        _ => (tr(lang, "其他", "Other"), pal.on_surface_variant),
    }
}

fn initiator_badge_tone(initiator: &str) -> BadgeTone {
    match initiator.trim().to_ascii_lowercase().as_str() {
        "app" => BadgeTone::Primary,
        "rule" => BadgeTone::Warning,
        "direct" => BadgeTone::Success,
        "proxy" => BadgeTone::Primary,
        _ => BadgeTone::Neutral,
    }
}

fn delay_style(
    delay: i64,
    error: Option<&str>,
    lang: Lang,
    pal: &Palette,
) -> Option<(String, Color32)> {
    if error.map(str::trim).is_some_and(|e| !e.is_empty()) {
        return Some((tr(lang, "失败", "Failed").to_string(), pal.error));
    }
    if delay < 0 {
        return Some((tr(lang, "超时", "Timeout").to_string(), pal.error));
    }
    let color = if delay <= 100 {
        pal.success
    } else if delay <= 500 {
        pal.warning
    } else {
        pal.error
    };
    Some((format!("{delay} ms"), color))
}

fn process_label(conn: &ConnectionInfo) -> String {
    let name = conn.process_name();
    let path = conn
        .process_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match (name, path) {
        (Some(n), Some(p)) if p != n => format!("{n}  ·  {p}"),
        (Some(n), _) => n,
        (None, Some(p)) => p.to_string(),
        (None, None) => String::new(),
    }
}

fn inbound_label(conn: &ConnectionInfo) -> String {
    let mut parts: Vec<String> = Vec::new();
    let ty = conn.inbound_type.trim();
    if !ty.is_empty() {
        parts.push(ty.to_string());
    }
    if let Some(n) = non_empty(&conn.inbound_name) {
        parts.push(n);
    }
    match (
        non_empty(&conn.inbound_ip),
        conn.inbound_port,
    ) {
        (Some(ip), Some(port)) => parts.push(format!("{ip}:{port}")),
        (Some(ip), None) => parts.push(ip),
        (None, Some(port)) => parts.push(format!(":{port}")),
        (None, None) => {}
    }
    if let Some(u) = non_empty(&conn.inbound_user) {
        parts.push(format!("user {u}"));
    }
    parts.join(" · ")
}

fn mitm_label(conn: &ConnectionInfo, lang: Lang) -> String {
    match (conn.mitm, conn.mitm_refused) {
        (true, true) => tr(lang, "已启用（已拒绝）", "Enabled (refused)").to_string(),
        (true, false) => tr(lang, "已启用", "Enabled").to_string(),
        _ => tr(lang, "未启用", "Off").to_string(),
    }
}

fn non_empty(value: &Option<String>) -> Option<String> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn format_start(ms: i64) -> String {
    match chrono::Local.timestamp_millis_opt(ms).single() {
        Some(dt) => dt.format("%Y-%m-%d %H:%M:%S").to_string(),
        None => "—".to_string(),
    }
}

fn format_clock(ms: i64) -> String {
    match chrono::Local.timestamp_millis_opt(ms).single() {
        Some(dt) => dt.format("%H:%M:%S").to_string(),
        None => "—".to_string(),
    }
}

fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push('…');
    out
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

fn paint_text_right(
    ui: &Ui,
    right_x: f32,
    y: f32,
    text: &str,
    font: &FontId,
    color: Color32,
) -> f32 {
    let w = text_w(ui, text, font);
    ui.painter().text(
        Pos2::new(right_x, y),
        Align2::RIGHT_CENTER,
        text,
        font.clone(),
        color,
    );
    w
}

fn pill_width(ui: &Ui, text: &str, font: &FontId, pad_x: f32) -> f32 {
    text_w(ui, text, font) + pad_x * 2.0
}

#[allow(clippy::too_many_arguments)]
fn pill(
    ui: &Ui,
    left: f32,
    center_y: f32,
    text: &str,
    font: &FontId,
    fill: Color32,
    fg: Color32,
    height: f32,
    pad_x: f32,
    radius: f32,
) -> f32 {
    let w = text_w(ui, text, font) + pad_x * 2.0;
    let rect = Rect::from_min_size(pos2(left, center_y - height * 0.5), vec2(w, height));
    ui.painter().rect_filled(rect, radius, fill);
    ui.painter()
        .text(rect.center(), Align2::CENTER_CENTER, text, font.clone(), fg);
    w
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn conn(id: u64) -> ConnectionInfo {
        ConnectionInfo {
            id,
            network: "tcp".into(),
            upload: 1024,
            download: 2048,
            ..Default::default()
        }
    }

    #[test]
    fn destination_prefers_host_then_sniff_then_remote_then_ip() {
        let mut c = conn(1);
        c.destination_ip = Some("10.0.0.1".into());
        c.destination_port = Some(443);
        assert_eq!(destination_label(&c), "10.0.0.1:443");
        c.remote_destination = Some("remote.example:8443".into());
        assert_eq!(destination_label(&c), "remote.example:8443");
        c.sniff_host = Some("sniff.example".into());
        assert_eq!(destination_label(&c), "sniff.example:443");
        c.host = Some("host.example".into());
        assert_eq!(destination_label(&c), "host.example:443");
    }

    #[test]
    fn destination_ipv6_keeps_port_out() {
        let mut c = conn(1);
        c.destination_ip = Some("2001:db8::1".into());
        c.destination_port = Some(443);
        assert_eq!(destination_label(&c), "2001:db8::1");
    }

    #[test]
    fn conn_summary_joins_process_rule_and_chains() {
        let mut c = conn(1);
        c.process = Some("firefox".into());
        c.rule = "DOMAIN-SUFFIX".into();
        c.rule_payload = "example.com".into();
        c.chains = vec!["exit".into(), "relay".into()];
        assert_eq!(
            conn_summary(&c),
            "firefox  ·  DOMAIN-SUFFIX example.com  ·  exit › relay"
        );
        // Long payloads are dropped from the compact row summary.
        c.rule_payload = "a-very-long-payload-that-does-not-fit-the-row".into();
        assert_eq!(conn_summary(&c), "firefox  ·  DOMAIN-SUFFIX  ·  exit › relay");
    }

    #[test]
    fn conn_summary_dash_when_nothing_known() {
        assert_eq!(conn_summary(&conn(9)), "—");
    }

    #[test]
    fn conn_search_matches_process_rule_and_chain() {
        let mut c = conn(1);
        c.process = Some("chrome".into());
        c.rule = "MATCH".into();
        c.chains = vec!["HK-01".into()];
        assert!(conn_matches(&c, "chrome"));
        assert!(conn_matches(&c, "match"));
        assert!(conn_matches(&c, "hk-01"));
        assert!(!conn_matches(&c, "firefox"));
    }

    #[test]
    fn conn_search_matches_remote_destination_host() {
        let mut c = conn(1);
        c.remote_destination = Some("api.example.com:443".into());
        assert!(conn_matches(&c, "api.example"));
    }

    #[test]
    fn dns_search_matches_domain_answer_upstream_and_initiator() {
        let entry = DnsEntry {
            id: 7,
            domain: "Example.COM".into(),
            qtype: "AAAA".into(),
            initiator: "proxy".into(),
            upstream: Some("https://dns.google/dns-query".into()),
            answers: vec!["2606:4700::1".into()],
            ..Default::default()
        };
        assert!(dns_matches(&entry, "example.com"));
        assert!(dns_matches(&entry, "2606"));
        assert!(dns_matches(&entry, "dns.google"));
        assert!(dns_matches(&entry, "proxy"));
        assert!(dns_matches(&entry, "aaaa"));
        assert!(!dns_matches(&entry, "cloudflare"));
    }

    #[test]
    fn frozen_capture_uses_live_totals_and_respects_cap() {
        let mut snap = EngineSnapshot::default();
        snap.connections = vec![conn(1), conn(2)];
        snap.conn_stats.open = 5;
        let frozen = Frozen::capture(&snap);
        assert_eq!(frozen.open, 5);
        assert_eq!(frozen.up, 2048);
        assert_eq!(frozen.down, 4096);
        assert_eq!(frozen.connections.len(), 2);
    }

    #[test]
    fn net_labels_and_tones() {
        let mut c = conn(1);
        assert_eq!(net_label(&c), "TCP");
        c.network = "udp".into();
        assert_eq!(net_label(&c), "UDP");
        c.network = "".into();
        assert_eq!(net_label(&c), "TCP");
    }

    #[test]
    fn inbound_label_combines_type_name_and_endpoint() {
        let mut c = conn(1);
        c.inbound_type = "Mixed".into();
        c.inbound_name = Some("mixed-in".into());
        c.inbound_ip = Some("127.0.0.1".into());
        c.inbound_port = Some(7890);
        c.inbound_user = Some("alice".into());
        assert_eq!(inbound_label(&c), "Mixed · mixed-in · 127.0.0.1:7890 · user alice");
    }

    #[test]
    fn truncate_chars_respects_limit() {
        assert_eq!(truncate_chars("abcdef", 4), "abcd…");
        assert_eq!(truncate_chars("abc", 4), "abc");
    }
}
