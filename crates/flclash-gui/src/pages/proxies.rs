//! Proxies page: proxy group tabs, node list/grid with latency badges, latency
//! testing, search/sort and display toggles.
//!
//! Owner: ui-pages-1.
//!
//! Layout:
//!   header (title + subtitle, refresh on the right)
//!   mode segmented (Rule/Global/Direct) + hide-timeout switch
//!   horizontally scrollable group tabs (active pill filled with primary)
//!   group toolbar (current selection, node count, "test all")
//!   search + sort + list/grid toggle
//!   scrollable node list / grid (cards)

use std::sync::Arc;
use std::time::Duration;

use eframe::egui::text::{LayoutJob, TextFormat, TextWrapping};
use eframe::egui::{
    self, pos2, vec2, Align, Color32, CursorIcon, FontId, Layout, Rect, Response, RichText, ScrollArea, Sense, Stroke,
    StrokeKind, Ui, UiBuilder,
};
use egui_phosphor::regular as ph;
use flclash_core::model::*;

use crate::app::{AppAction, Page, PageCtx};
use crate::components::{self, BadgeTone};
use crate::i18n::tr;
use crate::theme::{self, Palette};

const HOVER_BG_DARK: f32 = 0.07;
const HOVER_BG_LIGHT: f32 = 0.06;
/// Period for polling the engine's proxy states while this page is visible.
const REFRESH_INTERVAL_MS: i64 = 2000;

/// Per-page persistent UI state.
#[derive(Default)]
pub struct State {
    /// Selected group tab (resolved against the live group list every frame).
    selected_group: Option<String>,
    search: String,
    /// Timestamp of the last `refresh_states()` call for the periodic poll.
    last_refresh_ms: i64,
    /// Optimistic selection: (group, node, snapshot's previous `now`, set_at_ms).
    pending_select: Option<(String, String, Option<String>, i64)>,
    /// Optimistic mode: (target, snapshot's previous mode, set_at_ms).
    pending_mode: Option<(CoreMode, Option<CoreMode>, i64)>,
}

pub fn ui(ui: &mut Ui, cx: &mut PageCtx<'_>, state: &mut State) {
    let p = cx.theme.palette.clone();
    let dark = cx.dark;
    let lang = cx.lang;
    let now_ms = cx.now_ms;
    let snap = cx.snapshot.clone();
    let groups = ordered_groups(&snap);

    // Optimistic overlays expire as soon as the snapshot reflects the intent,
    // or after a short grace period if the engine never reflects it.
    if let Some((g, _, prev, at)) = &state.pending_select {
        let now = snap.proxy_groups.groups.iter().find(|x| &x.name == g).and_then(|x| x.now.as_deref());
        if now != prev.as_deref() || now_ms.saturating_sub(*at) > 2000 {
            state.pending_select = None;
        }
    }
    if let Some((_, prev, at)) = state.pending_mode {
        if snap.general.as_ref().map(|g| g.mode) != prev || now_ms.saturating_sub(at) > 2000 {
            state.pending_mode = None;
        }
    }

    // Periodic refresh while the page is visible.
    if now_ms.saturating_sub(state.last_refresh_ms) >= REFRESH_INTERVAL_MS {
        state.last_refresh_ms = now_ms;
        cx.engine.refresh_states();
    }
    ui.ctx().request_repaint_after(Duration::from_millis(500));

    let refresh_tip = tr(lang, "刷新代理状态", "Refresh proxy states");
    components::page_header(
        ui,
        tr(lang, "代理", "Proxies"),
        Some(tr(lang, "管理代理分组、切换节点并测试延迟", "Manage proxy groups, switch nodes and test latency")),
        |ui| {
            if components::icon_button(ui, ph::ARROWS_CLOCKWISE, refresh_tip).clicked() {
                state.last_refresh_ms = now_ms;
                cx.engine.refresh_states();
            }
        },
    );

    if groups.is_empty() {
        groups_empty(ui, cx, &snap, &p, lang, dark);
        return;
    }

    if !snap.engine.is_running() && !snap.applying {
        // Stopped-state preview: the groups and nodes below were parsed from
        // the current profile file (no core spawned); picks are persisted to
        // the profile and applied by the next connect.
        ui.add_space(6.0);
        egui::Frame::new()
            .fill(p.surface_low)
            .stroke(Stroke::new(1.0, p.outline_variant))
            .corner_radius(10.0)
            .inner_margin(egui::Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.label(RichText::new(ph::INFO).size(15.0).color(p.on_surface_variant));
                    ui.label(
                        RichText::new(tr(
                            lang,
                            "引擎未启动：以下为当前配置文件的分组与节点，选择后点击「连接」生效",
                            "Engine stopped: showing the profile's groups and nodes; your pick applies on connect",
                        ))
                        .size(12.5)
                        .color(p.on_surface_variant),
                    );
                });
            });
    }

    // ------------------------------------------------------------------
    // Mode segmented + hide-timeout switch
    // ------------------------------------------------------------------
    let mode = effective_mode(&snap, state, cx.settings.mode);
    let mut next_mode: Option<CoreMode> = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        next_mode = components::segmented(ui, "proxies-mode", &mode_options(lang), mode);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let mut hide = cx.settings.hide_timeout_proxies;
            let resp = components::switch(ui, &mut hide);
            if resp.changed() {
                cx.settings.hide_timeout_proxies = hide;
                cx.actions.push(AppAction::SettingsChanged { apply: false });
            }
            let _ = resp.on_hover_text(tr(
                lang,
                "隐藏延迟测试超时或失败的节点",
                "Hide nodes whose last latency test timed out or failed",
            ));
            ui.label(
                RichText::new(tr(lang, "隐藏超时节点", "Hide timeouts"))
                    .size(12.5)
                    .color(p.on_surface_variant),
            );
        });
    });
    if let Some(m) = next_mode {
        set_mode(cx, state, m);
    }

    // ------------------------------------------------------------------
    // Group tabs
    // ------------------------------------------------------------------
    ui.add_space(12.0);
    ScrollArea::horizontal()
        .id_salt("proxies-tabs")
        .auto_shrink([false, true])
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                for group_item in &groups {
                    let name = group_item.name.as_str();
                    let active = state.selected_group.as_deref() == Some(name);
                    let count = group_items(&snap, group_item).len();
                    if group_tab(ui, name, count, active, &p, dark) && !active {
                        state.selected_group = Some(name.to_string());
                    }
                }
            });
        });

    // Resolve the selected tab (default: current selection's group, else first).
    let selected_name = state
        .selected_group
        .as_deref()
        .or_else(|| default_group_name(&snap, &groups));
    let Some(g) = selected_name.and_then(|n| groups.iter().find(|g| g.name == n).copied()) else {
        return;
    };
    state.selected_group = Some(g.name.clone());

    let all_nodes: Vec<&str> = group_items(&snap, g);
    let base_now: Option<String> = group_selection(&snap, g).map(str::to_owned);
    let pending = state
        .pending_select
        .as_ref()
        .filter(|(pg, _, _, _)| *pg == g.name)
        .map(|(_, n, _, _)| (g.name.as_str(), n.as_str()));
    let now_owned: Option<String> = effective_now(&snap, g, pending).map(str::to_owned);
    let now = now_owned.as_deref();

    // ------------------------------------------------------------------
    // Group toolbar: current selection + test all
    // ------------------------------------------------------------------
    ui.add_space(12.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        ui.label(RichText::new(g.name.as_str()).size(14.0).strong().color(p.on_surface));
        let count_text = format!("{} {}", all_nodes.len(), tr(lang, "个选项", "items"));
        ui.label(RichText::new(count_text).size(12.0).color(p.on_surface_variant));

        let testing_any = all_nodes.iter().any(|n| snap.testing.contains(*n));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let label = if testing_any {
                tr(lang, "测试中…", "Testing…")
            } else {
                tr(lang, "测试全部", "Test all")
            };
            let icon = if testing_any { None } else { Some(ph::LIGHTNING) };
            let resp = components::outlined_button(ui, label, icon);
            if resp.clicked() && !testing_any {
                test_group(cx, &snap, g, lang);
            }
            let _ = resp.on_hover_text(tr(
                lang,
                "测试当前分组内全部节点的延迟",
                "Test latency of every node in this group",
            ));
        });
    });

    // ------------------------------------------------------------------
    // Toolbar: search + sort + list/grid toggle
    // ------------------------------------------------------------------
    ui.add_space(8.0);
    let display = cx.settings.proxies_display;
    let layout = cx.settings.proxies_layout;
    let sort = cx.settings.proxies_sort;
    let mut settings_changed = false;
    let testing_any = all_nodes.iter().any(|n| snap.testing.contains(*n));

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let search_resp = components::search_input(
            ui,
            "proxies-search",
            &mut state.search,
            tr(lang, "搜索节点…", "Search nodes…"),
            220.0,
        );
        let _ = search_resp.on_hover_text(tr(lang, "按名称筛选当前分组的节点", "Filter nodes in this group by name"));
        ui.add_space(2.0);

        if let Some(next) = sort_dropdown(ui, lang, sort, &p) {
            if next != sort {
                cx.settings.proxies_sort = next;
                settings_changed = true;
            }
        }
        if display_toggle(ui, display, &p, dark, lang) {
            cx.settings.proxies_display = match display {
                ProxiesDisplay::List => ProxiesDisplay::Grid,
                ProxiesDisplay::Grid => ProxiesDisplay::List,
            };
            settings_changed = true;
        }

        // Show a loading hint while a full latency test is running.
        if testing_any {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                components::spinner(ui);
                ui.label(
                    RichText::new(tr(lang, "正在测试延迟…", "Testing latency…"))
                        .size(12.0)
                        .color(p.on_surface_variant),
                );
            });
        }
    });

    if settings_changed {
        cx.actions.push(AppAction::SettingsChanged { apply: false });
    }

    // ------------------------------------------------------------------
    // Filter + sort the nodes of the current group
    // ------------------------------------------------------------------
    let query = state.search.trim().to_lowercase();
    let hidden_timeout = cx.settings.hide_timeout_proxies;
    let mut items: Vec<&str> = all_nodes
        .iter()
        .copied()
        .filter(|n| query.is_empty() || n.to_lowercase().contains(&query))
        .filter(|n| !hidden_timeout || is_group(&snap, n) || !is_timed_out(delay_of(&snap, n)))
        .collect();
    match sort {
        ProxiesSort::Default => {}
        ProxiesSort::Delay => items.sort_by(|a, b| {
            let ka = item_status(&snap, a);
            let kb = item_status(&snap, b);
            delay_key(ka).cmp(&delay_key(kb)).then_with(|| a.cmp(b))
        }),
        ProxiesSort::Name => items.sort_by(|a, b| a.cmp(b)),
    }

    // Keep a comfortable gap above the list.
    ui.add_space(8.0);

    // ------------------------------------------------------------------
    // Node list / grid
    // ------------------------------------------------------------------
    let mut clear_clicked = false;
    if items.is_empty() {
        clear_clicked = nodes_empty_state(ui, !query.is_empty(), &p, dark, lang);
    } else {
        let list_h = ui.available_height().max(84.0);
        ScrollArea::vertical()
            .id_salt("proxies-list")
            .auto_shrink([false, false])
            .max_height(list_h)
            .show(ui, |ui| {
                let gap = match layout {
                    ProxiesLayout::Loose => 10.0,
                    ProxiesLayout::Standard => 8.0,
                    ProxiesLayout::Tight => 6.0,
                };
                ui.spacing_mut().item_spacing = vec2(0.0, gap);
                let row_h = match layout {
                    ProxiesLayout::Loose => 66.0,
                    ProxiesLayout::Standard => 58.0,
                    ProxiesLayout::Tight => 48.0,
                };
                let card_h = match layout {
                    ProxiesLayout::Loose => 96.0,
                    ProxiesLayout::Standard => 88.0,
                    ProxiesLayout::Tight => 78.0,
                };
                let width = ui.available_width();
                match display {
                    ProxiesDisplay::List => {
                        for node in &items {
                            let node = *node;
                            let (rect, _) = ui.allocate_exact_size(vec2(width, row_h), Sense::hover());
                            let view = node_view(&snap, g, node, now);
                            if node_row(ui, rect, &g.name, node, &view, &p, dark, lang) {
                                state.pending_select =
                                    Some((g.name.clone(), node.to_string(), base_now.clone(), now_ms));
                                cx.engine.select_proxy(&g.name, node);
                            }
                        }
                    }
                    ProxiesDisplay::Grid => {
                        let cols = if width >= 840.0 {
                            3
                        } else if width >= 560.0 {
                            2
                        } else {
                            1
                        };
                        let col_gap = 10.0;
                        let card_w = ((width - col_gap * (cols - 1) as f32) / cols as f32).max(120.0).floor();
                        let mut idx = 0usize;
                        while idx < items.len() {
                            let (row_rect, _) = ui.allocate_exact_size(vec2(width, card_h), Sense::hover());
                            for c in 0..cols {
                                if idx + c >= items.len() {
                                    break;
                                }
                                let node = items[idx + c];
                                let card_rect = Rect::from_min_size(
                                    pos2(row_rect.left() + (card_w + col_gap) * c as f32, row_rect.top()),
                                    vec2(card_w, card_h),
                                );
                                let view = node_view(&snap, g, node, now);
                                if node_card(ui, card_rect, &g.name, node, &view, &p, dark, lang) {
                                    state.pending_select =
                                    Some((g.name.clone(), node.to_string(), base_now.clone(), now_ms));
                                    cx.engine.select_proxy(&g.name, node);
                                }
                            }
                            idx += cols;
                        }
                    }
                }
            });
    }
    if clear_clicked {
        state.search.clear();
    }
}

// ---------------------------------------------------------------------------
// Data helpers
// ---------------------------------------------------------------------------

/// Visible groups in `order`, followed by any visible groups missing from it.
fn ordered_groups(snap: &EngineSnapshot) -> Vec<&GroupInfo> {
    let groups = &snap.proxy_groups;
    let mut out: Vec<&GroupInfo> = Vec::with_capacity(groups.order.len());
    for name in &groups.order {
        if let Some(g) = groups.groups.iter().find(|g| &g.name == name && !g.hidden) {
            if !out.iter().any(|x| x.name == g.name) {
                out.push(g);
            }
        }
    }
    for g in &groups.groups {
        if !g.hidden && !out.iter().any(|x| x.name == g.name) {
            out.push(g);
        }
    }
    out
}

fn is_group(snap: &EngineSnapshot, name: &str) -> bool {
    snap.proxy_groups.groups.iter().any(|g| g.name == name)
}

/// Selectable items of a group: its `all` list in order (nested groups are
/// kept, since a group can be selected as the current outbound), without
/// duplicates. Falls back to every known node when the group has no list.
fn group_items<'a>(snap: &'a EngineSnapshot, g: &'a GroupInfo) -> Vec<&'a str> {
    let mut out: Vec<&'a str> = Vec::new();
    if let Some(all) = &g.all {
        for item in all {
            let item = item.as_str();
            if !out.contains(&item) {
                out.push(item);
            }
        }
    }
    if out.is_empty() {
        for n in &snap.proxy_groups.nodes {
            let name = n.name.as_str();
            if !out.contains(&name) {
                out.push(name);
            }
        }
    }
    out
}

/// Concrete (non-group) nodes of a group; used for latency testing.
fn concrete_nodes<'a>(snap: &'a EngineSnapshot, g: &'a GroupInfo) -> Vec<&'a str> {
    let items: Vec<&'a str> = group_items(snap, g).into_iter().filter(|n| !is_group(snap, n)).collect();
    if !items.is_empty() {
        return items;
    }
    let mut out: Vec<&'a str> = Vec::new();
    for n in &snap.proxy_groups.nodes {
        let name = n.name.as_str();
        if !out.contains(&name) {
            out.push(name);
        }
    }
    out
}

/// Default group tab: the group holding the current selection (preferring the
/// "Proxy"/"GLOBAL" heuristics), otherwise the first group.
fn default_group_name<'a>(snap: &EngineSnapshot, groups: &[&'a GroupInfo]) -> Option<&'a str> {
    if let Some(g) = groups.iter().find(|g| g.name == "Proxy" || g.name == "PROXY") {
        return Some(g.name.as_str());
    }
    // Prefer a regular group with an active selection so the landing tab shows
    // the current outbound; GLOBAL is usually a meta view over the others.
    if let Some(g) = groups
        .iter()
        .find(|g| g.name != "GLOBAL" && group_selection(snap, g).is_some())
    {
        return Some(g.name.as_str());
    }
    if let Some(g) = groups.iter().find(|g| g.name == "GLOBAL") {
        return Some(g.name.as_str());
    }
    if let Some(g) = groups.iter().find(|g| group_selection(snap, g).is_some()) {
        return Some(g.name.as_str());
    }
    groups.first().map(|g| g.name.as_str())
}

fn mode_options(lang: Lang) -> [(CoreMode, &'static str); 3] {
    [
        (CoreMode::Rule, tr(lang, "规则", "Rule")),
        (CoreMode::Global, tr(lang, "全局", "Global")),
        (CoreMode::Direct, tr(lang, "直连", "Direct")),
    ]
}

/// Effective current selection of a group (falls back to core `selections`).
fn group_selection<'a>(snap: &'a EngineSnapshot, g: &'a GroupInfo) -> Option<&'a str> {
    g.now
        .as_deref()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            snap.general
                .as_ref()
                .and_then(|gen| gen.selections.get(&g.name))
                .map(String::as_str)
                .filter(|s| !s.is_empty())
        })
}

fn effective_now<'a>(snap: &'a EngineSnapshot, g: &'a GroupInfo, pending: Option<(&'a str, &'a str)>) -> Option<&'a str> {
    if let Some((pg, pn)) = pending {
        if pg == g.name {
            return Some(pn);
        }
    }
    group_selection(snap, g)
}

fn effective_mode(snap: &EngineSnapshot, state: &State, fallback: CoreMode) -> CoreMode {
    let snap_mode = snap.general.as_ref().map(|g| g.mode);
    if let Some((target, prev, _)) = state.pending_mode {
        if snap_mode == prev {
            return target;
        }
    }
    snap_mode.unwrap_or(fallback)
}

fn set_mode(cx: &mut PageCtx, state: &mut State, mode: CoreMode) {
    let prev = cx.snapshot.general.as_ref().map(|g| g.mode);
    if prev == Some(mode) {
        return;
    }
    state.pending_mode = Some((mode, prev, cx.now_ms));
    cx.settings.mode = mode;
    cx.engine.set_mode(mode);
    // The shell only persists settings; the engine call above already
    // re-applies the configuration for the new mode.
    cx.actions.push(AppAction::SettingsChanged { apply: false });
}

fn delay_of(snap: &EngineSnapshot, node: &str) -> DelayStatus {
    snap.proxy_states
        .get(node)
        .map(|s| s.delay_status())
        .unwrap_or(DelayStatus::Untested)
}

/// Latency shown for a list entry. Group entries without their own history
/// borrow the latency of their current selection chain, which is what users
/// expect from a group row.
fn item_status(snap: &EngineSnapshot, node: &str) -> DelayStatus {
    let Some(g) = snap.proxy_groups.groups.iter().find(|g| g.name == node) else {
        return delay_of(snap, node);
    };
    let own = delay_of(snap, node);
    if own != DelayStatus::Untested {
        return own;
    }
    let mut cur: Option<&str> = group_selection(snap, g);
    for _ in 0..8 {
        let Some(name) = cur else { break };
        if let Some(gg) = snap.proxy_groups.groups.iter().find(|x| x.name == name) {
            let st = delay_of(snap, name);
            if st != DelayStatus::Untested {
                return st;
            }
            cur = group_selection(snap, gg);
        } else {
            return delay_of(snap, name);
        }
    }
    own
}

fn is_timed_out(status: DelayStatus) -> bool {
    matches!(status, DelayStatus::Timeout | DelayStatus::Failed)
}

/// Sort key: Ok first (fastest first), then Timeout, Failed, Untested.
fn delay_key(status: DelayStatus) -> (u8, i64) {
    match status {
        DelayStatus::Ok(ms) => (0, ms),
        DelayStatus::Timeout => (1, i64::MAX),
        DelayStatus::Failed => (2, i64::MAX),
        DelayStatus::Untested => (3, i64::MAX),
    }
}

/// Human kind label for a node (falls back to the node name for built-ins such
/// as `DIRECT`/`REJECT`, or a generic "node").
fn node_kind<'a>(snap: &'a EngineSnapshot, node: &'a str) -> &'a str {
    if let Some(g) = snap.proxy_groups.groups.iter().find(|g| g.name == node) {
        if !g.kind.is_empty() {
            return g.kind.as_str();
        }
    }
    if let Some(n) = snap.proxy_groups.nodes.iter().find(|n| n.name == node) {
        if !n.kind.is_empty() {
            return n.kind.as_str();
        }
    }
    let builtin = !node.is_empty()
        && node.len() <= 12
        && node.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '-' || c == '_');
    if builtin {
        node
    } else {
        "node"
    }
}

fn test_group(cx: &mut PageCtx, snap: &EngineSnapshot, g: &GroupInfo, lang: Lang) {
    let names: Vec<String> = concrete_nodes(snap, g).into_iter().map(str::to_owned).collect();
    if names.is_empty() {
        cx.actions.push(AppAction::Toast {
            text: tr(lang, "当前分组没有可测试的节点", "This group has no nodes to test").to_string(),
            level: NoticeLevel::Info,
        });
        return;
    }
    let url = (!cx.settings.delay_test_url.trim().is_empty()).then(|| cx.settings.delay_test_url.clone());
    let timeout = (cx.settings.delay_test_timeout_ms > 0).then_some(cx.settings.delay_test_timeout_ms);
    cx.engine.test_delays(names, url, timeout);
}

// ---------------------------------------------------------------------------
// Drawing / interaction
// ---------------------------------------------------------------------------

struct NodeView<'a> {
    selected: bool,
    pinned: bool,
    recommended: bool,
    status: DelayStatus,
    testing: bool,
    kind: &'a str,
}

fn node_view<'a>(snap: &'a EngineSnapshot, g: &'a GroupInfo, node: &'a str, now: Option<&str>) -> NodeView<'a> {
    NodeView {
        selected: now == Some(node),
        pinned: g.fixed.as_deref() == Some(node),
        recommended: g.expected_status.as_deref() == Some(node),
        status: item_status(snap, node),
        testing: snap.testing.contains(node),
        kind: node_kind(snap, node),
    }
}

fn group_tab(ui: &mut Ui, name: &str, count: usize, active: bool, p: &Palette, dark: bool) -> bool {
    let name_w = text_width_font(ui, name, theme::medium(13.0));
    let count_text = count.to_string();
    let count_w = text_width_font(ui, &count_text, theme::proportional(11.0));
    let w = 14.0 + name_w + 6.0 + count_w + 14.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 34.0), Sense::click());
    let hovered = resp.hovered();
    let painter = ui.painter_at(rect);
    if active {
        painter.rect_filled(rect, 17.0, p.primary);
    } else {
        let fill = if hovered {
            if dark {
                mix(p.card, Color32::WHITE, 0.07)
            } else {
                mix(p.card, p.on_surface, 0.045)
            }
        } else {
            p.card
        };
        painter.rect_filled(rect, 17.0, fill);
        painter.rect_stroke(
            rect,
            17.0,
            Stroke::new(
                1.0,
                if dark {
                    alpha(p.outline_variant, 0.42)
                } else {
                    alpha(p.outline_variant, 0.62)
                },
            ),
            StrokeKind::Inside,
        );
    }
    let (fg, fg_count) = if active {
        (p.on_primary, alpha(p.on_primary, 0.72))
    } else {
        (p.on_surface, p.on_surface_variant)
    };
    let x = rect.left() + 14.0;
    let ng = painter.layout_no_wrap(name.to_owned(), theme::medium(13.0), fg);
    let cg = painter.layout_no_wrap(count_text, theme::proportional(11.0), fg_count);
    painter.galley(pos2(x, rect.center().y - ng.size().y * 0.5), ng, fg);
    painter.galley(pos2(x + name_w + 6.0, rect.center().y - cg.size().y * 0.5), cg, fg_count);
    if hovered {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp.clicked()
}

fn sort_dropdown(ui: &mut Ui, lang: Lang, sort: ProxiesSort, p: &Palette) -> Option<ProxiesSort> {
    let options = [
        (ProxiesSort::Default, tr(lang, "默认排序", "Default").to_string()),
        (ProxiesSort::Delay, tr(lang, "按延迟排序", "By latency").to_string()),
        (ProxiesSort::Name, tr(lang, "按名称排序", "By name").to_string()),
    ];
    ui.label(RichText::new(tr(lang, "排序", "Sort")).size(12.0).color(p.on_surface_variant));
    components::dropdown(ui, "proxies-sort", &sort, &options, 128.0)
}

fn display_toggle(ui: &mut Ui, display: ProxiesDisplay, p: &Palette, dark: bool, lang: Lang) -> bool {
    ui.add_space(4.0);
    let mut clicked = false;
    let items = [
        (ProxiesDisplay::List, ph::LIST, tr(lang, "列表视图", "List view")),
        (ProxiesDisplay::Grid, ph::SQUARES_FOUR, tr(lang, "网格视图", "Grid view")),
    ];
    for (value, icon, tip) in items {
        let active = value == display;
        let size = 34.0;
        let (rect, resp) = ui.allocate_exact_size(vec2(size, size), Sense::click());
        let painter = ui.painter_at(rect);
        let hovered = resp.hovered();
        if active {
            painter.rect_filled(rect, 10.0, alpha(p.primary, if dark { 0.22 } else { 0.14 }));
            painter.rect_stroke(rect, 10.0, Stroke::new(1.0, alpha(p.primary, 0.55)), StrokeKind::Inside);
        } else if hovered {
            painter.rect_filled(rect, 10.0, hover_bg(p, dark));
        }
        let fg = if active { accent_fg(p.primary, dark) } else { p.on_surface_variant };
        let galley = painter.layout_no_wrap(icon.to_owned(), FontId::proportional(16.0), fg);
        painter.galley(
            pos2(rect.center().x - galley.size().x * 0.5, rect.center().y - galley.size().y * 0.5),
            galley,
            fg,
        );
        let resp = resp.on_hover_text(tip);
        if hovered {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        if resp.clicked() && !active {
            clicked = true;
        }
    }
    clicked
}

fn paint_node_surface(painter: &egui::Painter, rect: Rect, radius: f32, selected: bool, hovered: bool, p: &Palette, dark: bool) {
    painter.rect_filled(rect, radius, p.card);
    if selected {
        painter.rect_filled(rect, radius, alpha(p.primary, if dark { 0.14 } else { 0.08 }));
        painter.rect_stroke(rect, radius, Stroke::new(1.4, p.primary), StrokeKind::Inside);
    } else if hovered {
        painter.rect_filled(rect, radius, hover_bg(p, dark));
        painter.rect_stroke(rect, radius, Stroke::new(1.0, alpha(p.outline, 0.55)), StrokeKind::Inside);
    } else {
        painter.rect_stroke(
            rect,
            radius,
            Stroke::new(
                1.0,
                if dark {
                    alpha(p.outline_variant, 0.35)
                } else {
                    alpha(p.outline_variant, 0.55)
                },
            ),
            StrokeKind::Inside,
        );
    }
}

fn paint_marker(painter: &egui::Painter, c: egui::Pos2, selected: bool, p: &Palette) {
    if selected {
        painter.circle_filled(c, 9.0, p.primary);
        let check = painter.layout_no_wrap(ph::CHECK.to_string(), FontId::proportional(10.5), p.on_primary);
        painter.galley(
            pos2(c.x - check.size().x * 0.5, c.y - check.size().y * 0.5),
            check,
            p.on_primary,
        );
    } else {
        painter.circle_stroke(c, 8.0, Stroke::new(1.5, alpha(p.outline, 0.9)));
    }
}

/// One list row. Returns true when the row was clicked and should be selected.
#[allow(clippy::too_many_arguments)]
fn node_row(
    ui: &mut Ui,
    rect: Rect,
    group: &str,
    node: &str,
    view: &NodeView<'_>,
    p: &Palette,
    dark: bool,
    lang: Lang,
) -> bool {
    let resp = ui.interact(rect, ui.scope_id().with(("proxy-row", group, node)), Sense::click());
    let hovered = resp.hovered();
    let painter = ui.painter_at(rect);
    paint_node_surface(&painter, rect, 12.0, view.selected, hovered, p, dark);

    let marker_c = pos2(rect.left() + 27.0, rect.center().y);
    paint_marker(&painter, marker_c, view.selected, p);

    let rec_label = tr(lang, "推荐", "Top");
    let pin_label = tr(lang, "固定", "Pinned");
    let rec_tag_w = if view.recommended {
        tag_width(ui, Some(ph::STAR), rec_label) + 6.0
    } else {
        0.0
    };
    let pin_tag_w = if view.pinned {
        tag_width(ui, Some(ph::PUSH_PIN), pin_label) + 6.0
    } else {
        0.0
    };
    let badge_w = if view.testing {
        18.0
    } else {
        delay_badge_width(ui, view.status, lang)
    };
    let reserve = badge_w + rec_tag_w + pin_tag_w + 10.0;

    let name_left = rect.left() + 46.0;
    let two_line = rect.height() >= 54.0;
    let kind_w = text_width(ui, view.kind, 11.5);
    let base_max = (rect.right() - 16.0 - reserve - name_left).max(36.0);
    let name_max = if two_line {
        base_max
    } else {
        (base_max - kind_w.min(72.0) - 10.0).max(30.0)
    };
    let name_g = ellipsize_font(ui, node, theme::medium(14.0), p.on_surface, name_max);
    let name_w = name_g.size().x;
    let name_h = name_g.size().y;

    if two_line {
        painter.galley(pos2(name_left, rect.center().y - 9.0 - name_h * 0.5), name_g, p.on_surface);
        let kind_g = ellipsize(ui, view.kind, 11.5, p.on_surface_variant, base_max.max(40.0));
        painter.galley(
            pos2(name_left, rect.center().y + 10.5 - kind_g.size().y * 0.5),
            kind_g,
            p.on_surface_variant,
        );
    } else {
        painter.galley(pos2(name_left, rect.center().y - name_h * 0.5), name_g, p.on_surface);
        let x = name_left + name_w + 8.0;
        if x + kind_w <= rect.right() - 16.0 - reserve {
            let kind_g = ellipsize(ui, view.kind, 11.5, p.on_surface_variant, kind_w + 2.0);
            painter.galley(pos2(x, rect.center().y - kind_g.size().y * 0.5), kind_g, p.on_surface_variant);
        }
    }

    let badge_rect = Rect::from_min_max(pos2(rect.left() + 64.0, rect.top()), pos2(rect.right() - 14.0, rect.bottom()));
    let mut bc = child(ui, ("proxy-row-badges", group, node), badge_rect, Layout::right_to_left(Align::Center));
    bc.spacing_mut().item_spacing.x = 6.0;
    if view.testing {
        components::spinner(&mut bc);
    } else {
        let _ = components::delay_badge(&mut bc, view.status, lang);
    }
    if view.recommended {
        let (fg, bg) = tone_colors(BadgeTone::Warning, p, dark);
        let _ = mini_tag(&mut bc, Some(ph::STAR), rec_label, fg, bg);
    }
    if view.pinned {
        let (fg, bg) = tone_colors(BadgeTone::Primary, p, dark);
        let _ = mini_tag(&mut bc, Some(ph::PUSH_PIN), pin_label, fg, bg);
    }

    if hovered {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let mut tip = if view.selected {
        tr(lang, "当前选中", "Currently selected").to_string()
    } else {
        format!("{}: {node}", tr(lang, "切换到", "Switch to"))
    };
    if view.recommended {
        tip.push('\n');
        tip.push_str(tr(lang, "推荐节点", "Recommended node"));
    }
    if view.pinned {
        tip.push('\n');
        tip.push_str(tr(lang, "固定节点", "Pinned node"));
    }
    let resp = resp.on_hover_text(tip);
    resp.clicked() && !view.selected
}

/// One grid card. Returns true when the card was clicked and should be selected.
#[allow(clippy::too_many_arguments)]
fn node_card(
    ui: &mut Ui,
    rect: Rect,
    group: &str,
    node: &str,
    view: &NodeView<'_>,
    p: &Palette,
    dark: bool,
    lang: Lang,
) -> bool {
    let resp = ui.interact(rect, ui.scope_id().with(("proxy-card", group, node)), Sense::click());
    let hovered = resp.hovered();
    let painter = ui.painter_at(rect);
    paint_node_surface(&painter, rect, 14.0, view.selected, hovered, p, dark);

    let marker_c = pos2(rect.left() + 25.0, rect.top() + 27.0);
    paint_marker(&painter, marker_c, view.selected, p);

    let icon_slot = 24.0;
    let n_icons = view.recommended as u8 + view.pinned as u8;
    let icons_w = icon_slot * n_icons as f32 + if n_icons > 1 { 4.0 } else { 0.0 };
    let name_left = rect.left() + 43.0;
    let name_max = (rect.right() - 16.0 - icons_w - 6.0 - name_left).max(40.0);
    let name_g = ellipsize_font(ui, node, theme::medium(14.0), p.on_surface, name_max);
    let name_h = name_g.size().y;
    painter.galley(pos2(name_left, marker_c.y - name_h * 0.5), name_g, p.on_surface);

    let mut ix = rect.right() - 16.0;
    let mut badge_idx = 0usize;
    if view.recommended {
        ix = paint_icon_badge(
            &painter,
            ix,
            rect.top() + 16.0,
            icon_slot,
            ph::STAR,
            BadgeTone::Warning,
            p,
            dark,
            badge_idx,
        );
        badge_idx += 1;
    }
    if view.pinned {
        ix = paint_icon_badge(
            &painter,
            ix,
            rect.top() + 16.0,
            icon_slot,
            ph::PUSH_PIN,
            BadgeTone::Primary,
            p,
            dark,
            badge_idx,
        );
        badge_idx += 1;
    }
    let _ = (ix, badge_idx);

    // Second row: node kind on the left, latency on the right.
    let row2_y = rect.bottom() - 22.0;
    let kind_max = (rect.width() - 43.0 - 16.0 - 96.0).max(40.0);
    let kind_label = match view.kind {
        "node" => tr(lang, "节点", "Node"),
        other => other,
    };
    let kind_g = ellipsize(ui, kind_label, 11.5, p.on_surface_variant, kind_max);
    painter.galley(pos2(name_left, row2_y - kind_g.size().y * 0.5), kind_g, p.on_surface_variant);

    let badge_rect = Rect::from_min_max(
        pos2(rect.left() + 70.0, rect.bottom() - 42.0),
        pos2(rect.right() - 14.0, rect.bottom() - 4.0),
    );
    let mut bc = child(ui, ("proxy-card-badges", group, node), badge_rect, Layout::right_to_left(Align::Center));
    bc.spacing_mut().item_spacing.x = 6.0;
    if view.testing {
        components::spinner(&mut bc);
    } else {
        let _ = components::delay_badge(&mut bc, view.status, lang);
    }

    if hovered {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let mut tip = if view.selected {
        tr(lang, "当前选中", "Currently selected").to_string()
    } else {
        format!("{}: {node}", tr(lang, "切换到", "Switch to"))
    };
    if view.recommended {
        tip.push('\n');
        tip.push_str(tr(lang, "推荐节点", "Recommended node"));
    }
    if view.pinned {
        tip.push('\n');
        tip.push_str(tr(lang, "固定节点", "Pinned node"));
    }
    let resp = resp.on_hover_text(tip);
    resp.clicked() && !view.selected
}

/// Paints a small rounded icon badge anchored at `right_x`, returning the new
/// right edge for a following badge.
#[allow(clippy::too_many_arguments)]
fn paint_icon_badge(
    painter: &egui::Painter,
    right_x: f32,
    top: f32,
    size: f32,
    icon: &str,
    tone: BadgeTone,
    p: &Palette,
    dark: bool,
    index: usize,
) -> f32 {
    let gap = if index > 0 { 4.0 } else { 0.0 };
    let x = right_x - size - gap;
    let r = Rect::from_min_size(pos2(x, top), vec2(size, size));
    let (fg, bg) = tone_colors(tone, p, dark);
    painter.rect_filled(r, 7.0, bg);
    let g = painter.layout_no_wrap(icon.to_owned(), FontId::proportional(12.0), fg);
    painter.galley(
        pos2(r.center().x - g.size().x * 0.5, r.center().y - g.size().y * 0.5),
        g,
        fg,
    );
    x
}

fn mini_tag(ui: &mut Ui, icon: Option<&str>, text: &str, fg: Color32, bg: Color32) -> Response {
    let w = tag_width(ui, icon, text);
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 22.0), Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 11.0, bg);
    let mut x = rect.left() + 8.0;
    if let Some(icon) = icon {
        let g = painter.layout_no_wrap(icon.to_owned(), theme::icon(11.0), fg);
        let gw = g.size().x;
        painter.galley(pos2(x, rect.center().y - g.size().y * 0.5), g, fg);
        x += gw + 3.0;
    }
    let g = painter.layout_no_wrap(text.to_owned(), theme::medium(11.0), fg);
    painter.galley(pos2(x, rect.center().y - g.size().y * 0.5), g, fg);
    resp
}

fn tag_width(ui: &Ui, icon: Option<&str>, text: &str) -> f32 {
    let icon_w = icon.map(|i| text_width_font(ui, i, theme::icon(11.0)) + 3.0).unwrap_or(0.0);
    icon_w + text_width_font(ui, text, theme::medium(11.0)) + 16.0
}

/// Approximate rendered width of the shared `delay_badge` pill so row text can
/// reserve the right-hand space before laying out the child widgets.
fn delay_badge_width(ui: &Ui, status: DelayStatus, lang: Lang) -> f32 {
    let label = match status {
        DelayStatus::Untested => tr(lang, "未测试", "Untested").to_string(),
        DelayStatus::Ok(ms) => format!("{ms} ms"),
        DelayStatus::Timeout => tr(lang, "超时", "Timeout").to_string(),
        DelayStatus::Failed => tr(lang, "失败", "Failed").to_string(),
    };
    // Pill padding is 9 px per side; medium glyphs run slightly wider than the
    // proportional estimate, so keep a small safety margin.
    text_width_font(ui, &label, theme::medium(12.0)) + 22.0
}

// ---------------------------------------------------------------------------
// Empty / loading / error states
// ---------------------------------------------------------------------------

fn paint_panel(ui: &Ui, rect: Rect, p: &Palette, dark: bool) {
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 18.0, p.card);
    painter.rect_stroke(
        rect,
        18.0,
        Stroke::new(
            1.0,
            if dark {
                alpha(p.outline_variant, 0.35)
            } else {
                alpha(p.outline_variant, 0.55)
            },
        ),
        StrokeKind::Inside,
    );
}

fn icon_circle(ui: &mut Ui, icon: &str, fg: Color32, bg: Color32) {
    let size = 64.0;
    let (rect, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    let painter = ui.painter_at(rect);
    painter.circle_filled(rect.center(), size * 0.5, bg);
    let g = painter.layout_no_wrap(icon.to_owned(), FontId::proportional(28.0), fg);
    painter.galley(
        pos2(rect.center().x - g.size().x * 0.5, rect.center().y - g.size().y * 0.5),
        g,
        fg,
    );
}

/// What the proxies page shows when the snapshot has no proxy groups at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GroupsEmptyKind {
    /// An apply/start is in flight, or the core is still handshaking its way to
    /// an IPC session.
    Loading,
    /// The last apply/start failed.
    Failed,
    /// The engine is running but the current profile defines no proxy groups.
    RunningWithoutGroups,
    /// The engine is stopped: nothing is connecting.
    Stopped,
}

/// Truth table for the empty state. Same rule as the dashboard hero:
/// `connected` only means the IPC session is up (it stays true after stop and
/// after any ensure-session-only command), so it must not imply "connecting".
/// Only an apply/start in flight — or a core still handshaking before the
/// session exists — is loading. Anything else with no groups is either a
/// running engine without groups or a stopped engine.
fn groups_empty_kind(snap: &EngineSnapshot) -> GroupsEmptyKind {
    if matches!(snap.engine.state, EngineState::Failed) {
        return GroupsEmptyKind::Failed;
    }
    if snap.engine.is_running() {
        return GroupsEmptyKind::RunningWithoutGroups;
    }
    if snap.applying || (snap.core_running && !snap.connected) {
        return GroupsEmptyKind::Loading;
    }
    GroupsEmptyKind::Stopped
}

/// Shown when the snapshot has no proxy groups at all: loading, failed, or an
/// empty configuration.
fn groups_empty(ui: &mut Ui, cx: &mut PageCtx<'_>, snap: &EngineSnapshot, p: &Palette, lang: Lang, dark: bool) {
    let w = ui.available_width();
    let h = ui.available_height().max(160.0);
    let (rect, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
    paint_panel(ui, rect, p, dark);
    let inner = rect.shrink(24.0);
    let mut c = child(ui, "proxies-empty-groups", inner, Layout::top_down(Align::Center));

    let kind = groups_empty_kind(snap);
    let running = matches!(kind, GroupsEmptyKind::RunningWithoutGroups);

    if matches!(kind, GroupsEmptyKind::Loading) {
        c.add_space(((inner.height() - 120.0) * 0.42).max(12.0));
        components::spinner(&mut c);
        c.add_space(12.0);
        c.label(
            RichText::new(tr(lang, "正在连接核心…", "Connecting to the core…"))
                .size(15.5)
                .strong()
                .color(p.on_surface),
        );
        c.add_space(4.0);
        c.label(
            RichText::new(tr(
                lang,
                "连接完成后将自动加载代理分组与节点",
                "Proxy groups and nodes will load once connected",
            ))
            .size(12.5)
            .color(p.on_surface_variant),
        );
        return;
    }

    c.add_space(((inner.height() - 210.0) * 0.38).max(12.0));
    if matches!(kind, GroupsEmptyKind::Failed) {
        let (fg, bg) = tone_colors(BadgeTone::Error, p, dark);
        icon_circle(&mut c, ph::WARNING_CIRCLE, fg, bg);
        c.add_space(14.0);
        c.label(
            RichText::new(tr(lang, "核心启动失败", "Core failed to start"))
                .size(17.0)
                .strong()
                .color(p.on_surface),
        );
        c.add_space(4.0);
        c.label(
            RichText::new(tr(
                lang,
                "请检查配置或查看日志，然后重试",
                "Check the profile or logs, then try again",
            ))
            .size(12.5)
            .color(p.on_surface_variant),
        );
        c.add_space(16.0);
        if components::tonal_button(&mut c, tr(lang, "查看日志", "View logs"), Some(ph::SCROLL)).clicked() {
            cx.actions.push(AppAction::SwitchPage(Page::Logs));
        }
        return;
    }

    let fg = accent_fg(p.primary, dark);
    let bg = alpha(p.primary, if dark { 0.18 } else { 0.10 });
    icon_circle(&mut c, ph::SHARE_NETWORK, fg, bg);
    c.add_space(14.0);
    c.label(
        RichText::new(tr(lang, "暂无代理组", "No proxy groups yet"))
            .size(17.0)
            .strong()
            .color(p.on_surface),
    );
    c.add_space(4.0);
    c.label(
        RichText::new(if running {
            tr(
                lang,
                "当前配置未包含代理组，请检查配置内容",
                "The current profile has no proxy groups; check its content",
            )
        } else {
            tr(
                lang,
                "当前配置未包含代理分组，或尚未选择配置文件",
                "The current profile has no proxy groups, or no profile is selected",
            )
        })
        .size(12.5)
        .color(p.on_surface_variant),
    );
    c.add_space(16.0);
    let (text, icon, page) = if running {
        (tr(lang, "前往配置", "Go to profiles"), ph::STACK, Page::Profiles)
    } else {
        (tr(lang, "前往仪表盘", "Go to dashboard"), ph::HOUSE, Page::Dashboard)
    };
    if components::tonal_button(&mut c, text, Some(icon)).clicked() {
        cx.actions.push(AppAction::SwitchPage(page));
    }
}

/// Shown when the current group has no nodes to render (empty list, search
/// without matches, or every node hidden as timed out). Returns true when the
/// "clear search" action was clicked.
fn nodes_empty_state(ui: &mut Ui, has_search: bool, p: &Palette, dark: bool, lang: Lang) -> bool {
    let w = ui.available_width();
    let h = ui.available_height().max(160.0);
    let (rect, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
    paint_panel(ui, rect, p, dark);
    let inner = rect.shrink(24.0);
    let mut c = child(ui, "proxies-empty-nodes", inner, Layout::top_down(Align::Center));
    c.add_space(((inner.height() - 180.0) * 0.36).max(12.0));
    if has_search {
        let fg = accent_fg(p.primary, dark);
        let bg = alpha(p.primary, if dark { 0.18 } else { 0.10 });
        icon_circle(&mut c, ph::MAGNIFYING_GLASS, fg, bg);
        c.add_space(14.0);
        c.label(
            RichText::new(tr(lang, "没有匹配的节点", "No matching nodes"))
                .size(16.0)
                .strong()
                .color(p.on_surface),
        );
        c.add_space(4.0);
        c.label(
            RichText::new(tr(
                lang,
                "试试其他关键词，或清除搜索条件",
                "Try another keyword, or clear the search",
            ))
            .size(12.5)
            .color(p.on_surface_variant),
        );
        c.add_space(14.0);
        components::text_button(&mut c, tr(lang, "清除搜索", "Clear search"), Some(ph::X)).clicked()
    } else {
        let (fg, bg) = tone_colors(BadgeTone::Warning, p, dark);
        icon_circle(&mut c, ph::WARNING_CIRCLE, fg, bg);
        c.add_space(14.0);
        c.label(
            RichText::new(tr(lang, "没有可显示的节点", "No nodes to show"))
                .size(16.0)
                .strong()
                .color(p.on_surface),
        );
        c.add_space(4.0);
        c.label(
            RichText::new(tr(
                lang,
                "当前分组为空，或已隐藏全部超时节点",
                "This group is empty, or every timed-out node is hidden",
            ))
            .size(12.5)
            .color(p.on_surface_variant),
        );
        false
    }
}

// ---------------------------------------------------------------------------
// Small shared helpers
// ---------------------------------------------------------------------------

fn child(ui: &mut Ui, id: impl std::hash::Hash + std::fmt::Debug, rect: Rect, layout: Layout) -> Ui {
    ui.new_child(UiBuilder::new().id_salt(id).max_rect(rect).layout(layout))
}

fn hover_bg(p: &Palette, dark: bool) -> Color32 {
    let a = if dark { HOVER_BG_DARK } else { HOVER_BG_LIGHT };
    if dark {
        alpha(Color32::WHITE, a)
    } else {
        alpha(p.on_surface, a)
    }
}

fn accent_fg(base: Color32, dark: bool) -> Color32 {
    if dark {
        mix(base, Color32::WHITE, 0.35)
    } else {
        mix(base, Color32::BLACK, 0.25)
    }
}

fn tone_colors(tone: BadgeTone, p: &Palette, dark: bool) -> (Color32, Color32) {
    let (base, alpha_bg) = match tone {
        BadgeTone::Primary => (p.primary, 0.20),
        BadgeTone::Success => (p.success, 0.20),
        BadgeTone::Warning => (p.warning, 0.20),
        BadgeTone::Error => (p.error, 0.20),
        BadgeTone::Neutral => (p.on_surface_variant, 0.14),
    };
    let fg = if tone == BadgeTone::Neutral {
        p.on_surface_variant
    } else if dark {
        mix(base, Color32::WHITE, 0.45)
    } else {
        mix(base, Color32::BLACK, 0.35)
    };
    (fg, alpha(base, alpha_bg))
}

fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let lerp = |x: u8, y: u8| -> u8 { (x as f32 + (y as f32 - x as f32) * t).round().clamp(0.0, 255.0) as u8 };
    Color32::from_rgba_unmultiplied(lerp(a.r(), b.r()), lerp(a.g(), b.g()), lerp(a.b(), b.b()), lerp(a.a(), b.a()))
}

fn alpha(c: Color32, a: f32) -> Color32 {
    let [r, g, b, _] = c.to_srgba_unmultiplied();
    Color32::from_rgba_unmultiplied(r, g, b, (a.clamp(0.0, 1.0) * 255.0).round() as u8)
}

fn ellipsize(ui: &Ui, text: &str, size: f32, color: Color32, max_w: f32) -> Arc<egui::Galley> {
    ellipsize_font(ui, text, theme::proportional(size), color, max_w)
}

fn ellipsize_font(ui: &Ui, text: &str, font: FontId, color: Color32, max_w: f32) -> Arc<egui::Galley> {
    let mut job = LayoutJob::single_section(
        text.to_owned(),
        TextFormat {
            font_id: font,
            color,
            ..Default::default()
        },
    );
    job.wrap = TextWrapping {
        max_width: max_w.max(1.0),
        max_rows: 1,
        break_anywhere: false,
        overflow_character: Some('…'),
    };
    ui.painter().layout_job(job)
}

fn text_width(ui: &Ui, text: &str, size: f32) -> f32 {
    text_width_font(ui, text, theme::proportional(size))
}

fn text_width_font(ui: &Ui, text: &str, font: FontId) -> f32 {
    ui.painter()
        .layout_no_wrap(text.to_owned(), font, Color32::WHITE)
        .size()
        .x
}

#[cfg(test)]
mod groups_empty_tests {
    use super::{GroupsEmptyKind, groups_empty_kind};
    use flclash_core::model::{EngineSnapshot, EngineState};

    fn snapshot(state: EngineState, connected: bool, applying: bool, core_running: bool) -> EngineSnapshot {
        let mut snap = EngineSnapshot::default();
        snap.connected = connected;
        snap.applying = applying;
        snap.core_running = core_running;
        snap.engine.state = state;
        snap
    }

    /// Regression (Round 12; user report: open the app without connecting,
    /// click the proxies menu, and the page spun on "正在连接核心…" forever):
    /// a session that merely exists — spawned without an applied config — is
    /// not "connecting". With the engine stopped the page must show the
    /// stopped/connect hint instead of a permanent spinner.
    #[test]
    fn a_connected_session_without_an_in_flight_apply_is_not_loading() {
        assert_eq!(
            groups_empty_kind(&snapshot(EngineState::Initialized, true, false, true)),
            GroupsEmptyKind::Stopped
        );
        assert_eq!(
            groups_empty_kind(&snapshot(EngineState::Created, false, false, false)),
            GroupsEmptyKind::Stopped
        );
    }

    #[test]
    fn an_apply_or_start_in_flight_is_loading() {
        assert_eq!(
            groups_empty_kind(&snapshot(EngineState::Created, false, true, false)),
            GroupsEmptyKind::Loading
        );
        assert_eq!(
            groups_empty_kind(&snapshot(EngineState::Initialized, true, true, true)),
            GroupsEmptyKind::Loading
        );
        // The core is up but has not completed the handshake yet.
        assert_eq!(
            groups_empty_kind(&snapshot(EngineState::Created, false, false, true)),
            GroupsEmptyKind::Loading
        );
    }

    #[test]
    fn failed_and_running_take_precedence_over_loading() {
        assert_eq!(
            groups_empty_kind(&snapshot(EngineState::Failed, true, false, true)),
            GroupsEmptyKind::Failed
        );
        assert_eq!(
            groups_empty_kind(&snapshot(EngineState::Failed, false, true, false)),
            GroupsEmptyKind::Failed
        );
        assert_eq!(
            groups_empty_kind(&snapshot(EngineState::Running, true, true, true)),
            GroupsEmptyKind::RunningWithoutGroups
        );
    }
}
