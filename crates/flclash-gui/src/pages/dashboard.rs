//! Dashboard page: hero connection status, live traffic, usage stats, current
//! profile summary and a quick proxy switcher.
//!
//! Owner: ui-pages-1.

use std::sync::Arc;
use std::time::Duration;

use eframe::egui::text::{LayoutJob, TextFormat, TextWrapping};
use eframe::egui::{
    self, pos2, vec2, Align, Align2, Color32, FontId, Label, Layout, Rect, RichText, ScrollArea, Sense, Shape, Stroke,
    StrokeKind, Ui, UiBuilder,
};
use egui_phosphor::regular as ph;
use flclash_core::model::*;

use crate::app::{AppAction, Page, PageCtx};
use crate::components::{self, BadgeTone};
use crate::i18n::tr;
use crate::theme::{self, Palette};

const HERO_H: f32 = 196.0;
const BOTTOM_H: f32 = 304.0;
const HOVER_BG_DARK: f32 = 0.07;
const HOVER_BG_LIGHT: f32 = 0.06;

/// Per-page persistent UI state (owned by the shell's `PageState`).
#[derive(Default)]
pub struct State {
    auto_probed: bool,
    ip_probe: Option<IpProbe>,
    pending_mode: Option<(CoreMode, Option<CoreMode>, i64)>,
    pending_select: Option<(String, String, Option<String>, i64)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConnState {
    Running,
    Connecting,
    Failed,
    Stopped,
}

struct OutboundView {
    name: String,
    color: Color32,
    delay: Option<DelayStatus>,
    testing: bool,
    hint: Option<String>,
}

/// Optimistic exit-IP probe state. The engine reports `outbound_probing` and
/// `outbound_probe_error` in the snapshot; this covers the frames before the
/// snapshot reflects a trigger and lets the panel react the same frame.
struct IpProbe {
    at: i64,
    before_ip: Option<String>,
    before_error: Option<String>,
    seen_engine: bool,
}

impl IpProbe {
    fn trigger(at: i64, snap: &EngineSnapshot) -> Self {
        Self {
            at,
            before_ip: snap.outbound_ip.as_ref().map(|i| i.ip.clone()),
            before_error: snap.outbound_probe_error.clone(),
            seen_engine: false,
        }
    }
}

pub fn ui(ui: &mut Ui, cx: &mut PageCtx<'_>, state: &mut State) {
    let p = cx.theme.palette.clone();
    let dark = cx.dark;
    let lang = cx.lang;
    let now_ms = cx.now_ms;
    let snap = cx.snapshot.clone();

    // Optimistic overlays expire as soon as the snapshot reflects the intent,
    // or after a short grace period if the engine never reflects it.
    if let Some((_, prev, at)) = state.pending_mode {
        if snap.general.as_ref().map(|g| g.mode) != prev || now_ms.saturating_sub(at) > 2000 {
            state.pending_mode = None;
        }
    }
    if let Some((group, _, prev, at)) = &state.pending_select {
        let current = snap
            .proxy_groups
            .groups
            .iter()
            .find(|g| &g.name == group)
            .and_then(|g| group_selection(&snap, g));
        if current != prev.as_deref() || now_ms.saturating_sub(*at) > 2000 {
            state.pending_select = None;
        }
    }
    if let Some(probe) = state.ip_probe.as_mut() {
        let current_ip = snap.outbound_ip.as_ref().map(|i| i.ip.as_str());
        let current_error = snap.outbound_probe_error.as_deref();
        if snap.outbound_probing {
            probe.seen_engine = true;
        }
        let elapsed = now_ms.saturating_sub(probe.at);
        let answered = current_ip != probe.before_ip.as_deref()
            || current_error != probe.before_error.as_deref();
        let engine_done = probe.seen_engine && !snap.outbound_probing;
        // Synthetic/demo probes never raise `outbound_probing`, and a fast
        // failure can collapse start+error into one snapshot update. End the
        // optimistic spinner once the engine has had time to record a result
        // that left both IP and error text unchanged; retries after an error
        // get a shorter grace because the old error is already on screen.
        let grace = if probe.before_error.is_some() { 1200 } else { 2500 };
        let unobserved = !probe.seen_engine && !snap.outbound_probing && elapsed > grace;
        let stale = answered
            || engine_done
            || unobserved
            || elapsed > 35_000
            || !snap.engine.is_running();
        if stale {
            state.ip_probe = None;
        }
    }

    let running = conn_state(&snap) == ConnState::Running;
    if !running {
        state.auto_probed = false;
    }
    if running && snap.outbound_ip.is_none() && snap.outbound_probe_error.is_none() && !state.auto_probed {
        state.auto_probed = true;
        state.ip_probe = Some(IpProbe::trigger(now_ms, &snap));
        cx.engine.probe_outbound_ip(None);
    }

    let profile = cx
        .settings
        .current_profile_id
        .and_then(|id| cx.profiles.iter().find(|pr| pr.id == id).cloned());

    let subtitle = tr(lang, "实时掌握连接状态、流量与当前出口", "Live connection status, traffic and exit node").to_string();
    components::page_header(ui, tr(lang, "仪表盘", "Dashboard"), Some(&subtitle), |ui| {
        let tip = tr(lang, "刷新状态并检测出口 IP", "Refresh status and exit IP");
        if components::icon_button(ui, ph::ARROWS_CLOCKWISE, tip).clicked() {
            cx.engine.refresh_states();
            if running {
                state.ip_probe = Some(IpProbe::trigger(now_ms, &snap));
                cx.engine.probe_outbound_ip(None);
            } else {
                cx.actions.push(AppAction::Toast {
                    text: tr(lang, "核心未运行，已刷新状态", "Core is not running; status refreshed").to_string(),
                    level: NoticeLevel::Info,
                });
            }
        }
    });

    ScrollArea::vertical()
        .id_salt("dashboard-scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing = vec2(16.0, 16.0);
            ui.add_space(8.0);
            hero_card(ui, cx, state, &snap, profile.as_ref(), &p, lang, dark);
            if !snap.engine.faults.is_empty() {
                fault_banner(ui, &snap.engine.faults, &p, lang);
            }
            traffic_card(ui, cx, &snap, &p, lang);
            stats_row(ui, &snap, &p, lang, dark);
            bottom_row(ui, cx, state, &snap, profile.as_ref(), &p, lang, dark);
            ui.add_space(4.0);
        });

    ui.ctx().request_repaint_after(Duration::from_millis(500));
}

// ---------------------------------------------------------------------------
// State helpers
// ---------------------------------------------------------------------------

fn conn_state(snap: &EngineSnapshot) -> ConnState {
    // `connected` only means the IPC session is up: it stays true after a stop
    // and after any ensure-session-only command (mode patch, delay test, ...),
    // so it must not imply "connecting". Only an apply/start in flight is
    // connecting; the engine state stays authoritative for running/failed.
    if snap.engine.is_running() {
        return ConnState::Running;
    }
    match snap.engine.state {
        EngineState::Failed => ConnState::Failed,
        _ if snap.applying => ConnState::Connecting,
        _ => ConnState::Stopped,
    }
}

fn state_accent(cs: ConnState, p: &Palette) -> Color32 {
    match cs {
        ConnState::Running => p.primary,
        ConnState::Connecting => p.warning,
        ConnState::Failed => p.error,
        ConnState::Stopped => mix(p.primary, p.outline, 0.62),
    }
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

/// First real (non-GLOBAL) group with a current selection; used as the
/// "primary" group for rule mode and dashboard previews.
fn primary_group(snap: &EngineSnapshot) -> Option<&GroupInfo> {
    let by_name = |name: &str| snap.proxy_groups.groups.iter().find(|g| g.name == name && !g.hidden);
    let ordered: Vec<&GroupInfo> = snap.proxy_groups.order.iter().filter_map(|n| by_name(n)).collect();
    if let Some(g) = ordered
        .iter()
        .find(|g| g.name != "GLOBAL" && group_selection(snap, g).is_some())
    {
        return Some(*g);
    }
    if let Some(g) = ordered.iter().find(|g| group_selection(snap, g).is_some()) {
        return Some(*g);
    }
    if let Some(g) = ordered.iter().find(|g| g.name != "GLOBAL") {
        return Some(*g);
    }
    if let Some(g) = snap.proxy_groups.groups.iter().find(|g| !g.hidden) {
        return Some(g);
    }
    None
}

/// Follow the group selection chain until a concrete node is reached. Also
/// returns the group that directly holds the node (shown as the hint).
fn resolve_outbound_node<'a>(
    snap: &'a EngineSnapshot,
    start_group: &'a str,
    start_node: &'a str,
    pending: Option<(&'a str, &'a str)>,
) -> (&'a str, String) {
    let mut node = start_node;
    let mut holder = start_group.to_string();
    for _ in 0..6 {
        let Some(g) = snap.proxy_groups.groups.iter().find(|g| g.name == node) else {
            break;
        };
        let Some(next) = effective_now(snap, g, pending) else {
            break;
        };
        if next == node {
            break;
        }
        holder = g.name.clone();
        node = next;
    }
    (node, holder)
}

fn pick_selection<'a>(
    snap: &'a EngineSnapshot,
    pending: Option<(&'a str, &'a str)>,
    g: Option<&'a GroupInfo>,
) -> Option<(&'a GroupInfo, &'a str)> {
    g.and_then(|g| effective_now(snap, g, pending).map(|n| (g, n)))
}

fn outbound_view(snap: &EngineSnapshot, state: &State, mode: CoreMode, p: &Palette, lang: Lang) -> OutboundView {
    let pending: Option<(&str, &str)> = state
        .pending_select
        .as_ref()
        .map(|(g, n, _, _)| (g.as_str(), n.as_str()));
    let global = snap.proxy_groups.groups.iter().find(|g| g.name == "GLOBAL" && !g.hidden);

    if mode == CoreMode::Direct {
        return OutboundView {
            name: tr(lang, "直连", "Direct").to_string(),
            color: p.on_surface,
            delay: None,
            testing: false,
            hint: Some(tr(lang, "全局直连", "Direct mode").to_string()),
        };
    }

    // The stopped-state proxy preview fills `proxy_groups` from the profile
    // file, so the dashboard must not present a preview pick as the *active*
    // exit: only a running engine (or an apply/start in flight) has one.
    let chosen = if !snap.engine.is_running() && !snap.applying {
        None
    } else if mode == CoreMode::Global {
        pick_selection(snap, pending, global).or_else(|| pick_selection(snap, pending, primary_group(snap)))
    } else {
        pick_selection(snap, pending, primary_group(snap)).or_else(|| pick_selection(snap, pending, global))
    };
    let Some((group, node)) = chosen else {
        return OutboundView {
            name: "—".to_string(),
            color: p.on_surface_variant,
            delay: None,
            testing: false,
            hint: None,
        };
    };

    let (node, holder) = resolve_outbound_node(snap, &group.name, node, pending);
    let kind = snap.proxy_groups.nodes.iter().find(|n| n.name == node).map(|n| n.kind.as_str());
    let direct = node == "DIRECT" || kind == Some("Direct");
    let reject = node == "REJECT" || kind == Some("Reject");
    let hint = if holder == "GLOBAL" || holder.as_str() == node {
        None
    } else {
        Some(format!("· {}", holder))
    };
    if direct {
        return OutboundView {
            name: tr(lang, "直连", "Direct").to_string(),
            color: p.on_surface,
            delay: None,
            testing: false,
            hint,
        };
    }
    if reject {
        return OutboundView {
            name: tr(lang, "拒绝", "Reject").to_string(),
            color: p.error,
            delay: None,
            testing: false,
            hint,
        };
    }
    let status = snap
        .proxy_states
        .get(node)
        .map(|s| s.delay_status())
        .filter(|s| !matches!(s, DelayStatus::Untested));
    OutboundView {
        name: node.to_string(),
        color: p.on_surface,
        delay: status,
        testing: snap.testing.contains(node),
        hint,
    }
}

// ---------------------------------------------------------------------------
// Hero card
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn hero_card(
    ui: &mut Ui,
    cx: &mut PageCtx,
    state: &mut State,
    snap: &EngineSnapshot,
    profile: Option<&Profile>,
    p: &Palette,
    lang: Lang,
    dark: bool,
) {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(width, HERO_H), Sense::hover());
    let cs = conn_state(snap);
    let accent = state_accent(cs, p);
    let painter = ui.painter_at(rect);
    let radius = 20.0;

    let shadow = egui::epaint::Shadow {
        offset: [0, 8],
        blur: 18,
        spread: 0,
        color: if dark { alpha(Color32::BLACK, 0.36) } else { alpha(Color32::BLACK, 0.12) },
    };
    painter.add(shadow.as_shape(rect, radius));

    let tint_a = mix(accent, p.card, if dark { 0.60 } else { 0.80 });
    let tint_b = mix(accent, p.card, if dark { 0.90 } else { 0.96 });
    let glow = if dark { 0.42 } else { 0.28 };
    paint_rounded_gradient(&painter, rect, radius, |pt| {
        let tx = ((pt.x - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0);
        let ty = ((pt.y - rect.top()) / rect.height().max(1.0)).clamp(0.0, 1.0);
        let base = mix(tint_a, tint_b, (tx * 0.55 + ty * 0.45).clamp(0.0, 1.0));
        let d = (pt - rect.left_top()).length() / (rect.width() * 0.85).max(1.0);
        let g = (1.0 - d.clamp(0.0, 1.0)).powf(2.2) * glow;
        mix(base, accent, g)
    });
    painter.rect_stroke(
        rect,
        radius,
        Stroke::new(1.0, mix(accent, p.card, if dark { 0.45 } else { 0.62 })),
        StrokeKind::Inside,
    );

    let inner = rect.shrink2(vec2(24.0, 20.0));
    let show_panel = inner.width() >= 560.0;
    let panel_w = (inner.width() * 0.31).clamp(220.0, 320.0);
    let gap = 20.0;
    let left_w = if show_panel {
        (inner.width() - panel_w - gap).max(180.0)
    } else {
        inner.width()
    };
    let left_rect = Rect::from_min_size(inner.min, vec2(left_w, inner.height()));
    let panel_rect = Rect::from_min_size(pos2(inner.max.x - panel_w, inner.min.y), vec2(panel_w, inner.height()));

    {
        let mut c = child(ui, "hero-left", left_rect, Layout::top_down(Align::Min));
        c.spacing_mut().item_spacing = vec2(8.0, 7.0);

        c.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if cs == ConnState::Connecting {
                components::spinner(ui);
            }
            let (label, fg, bg, dot) = status_pill_colors(cs, p, dark, lang);
            let _ = pill(ui, label, fg, bg, Some(dot));
            if let Some(core) = &snap.core {
                let ver = core.version.trim();
                if !ver.is_empty() {
                    ui.label(
                        RichText::new(format!("v{}", ver.trim_start_matches('v')))
                            .size(12.0)
                            .color(p.on_surface_variant),
                    );
                }
            }
        });

        let (title, title_color) = match profile {
            Some(pr) => (pr.label.clone(), p.on_surface),
            None => (
                tr(lang, "未选择配置", "No profile selected").to_string(),
                mix(p.on_surface, p.on_surface_variant, 0.35),
            ),
        };
        c.add(Label::new(RichText::new(title).size(26.0).color(title_color)).truncate());

        let mode = effective_mode(snap, state, cx.settings.mode);
        let view = outbound_view(snap, state, mode, p, lang);
        outbound_row(&mut c, &view, left_w, p, lang);

        c.add_space(2.0);
        c.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let running_like = matches!(cs, ConnState::Running | ConnState::Connecting);
            let (btn_text, btn_icon) = if running_like {
                (tr(lang, "断开连接", "Disconnect"), ph::STOP)
            } else {
                (tr(lang, "连接", "Connect"), ph::POWER)
            };
            if components::primary_button(ui, btn_text, Some(btn_icon)).clicked() {
                if running_like {
                    cx.actions.push(AppAction::StopEngine);
                } else if profile.is_some() {
                    cx.actions.push(AppAction::StartEngine);
                } else {
                    cx.actions.push(AppAction::Toast {
                        text: tr(lang, "请先在配置页选择或导入配置文件", "Choose or import a profile first").to_string(),
                        level: NoticeLevel::Warning,
                    });
                    cx.actions.push(AppAction::SwitchPage(Page::Profiles));
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let options = mode_options(lang);
                if let Some(m) = components::segmented(ui, "dashboard-mode", &options, mode) {
                    set_mode(cx, state, m);
                }
            });
        });
    }

    if show_panel {
        exit_ip_panel(ui, panel_rect, cx, state, snap, p, lang, dark, cs == ConnState::Running);
    }
}

fn exit_ip_panel(
    ui: &mut Ui,
    rect: Rect,
    cx: &mut PageCtx,
    state: &mut State,
    snap: &EngineSnapshot,
    p: &Palette,
    lang: Lang,
    dark: bool,
    running: bool,
) {
    let painter = ui.painter_at(rect);
    let radius = 14.0;
    let fill = if dark { alpha(p.inset, 0.82) } else { alpha(p.card, 0.86) };
    painter.rect_filled(rect, radius, fill);
    painter.rect_stroke(
        rect,
        radius,
        Stroke::new(
            1.0,
            if dark {
                alpha(Color32::WHITE, 0.07)
            } else {
                alpha(p.outline_variant, 0.45)
            },
        ),
        StrokeKind::Inside,
    );

    let inner = rect.shrink(12.0);
    let mut c = child(ui, "hero-exit", inner, Layout::top_down(Align::Min));
    c.spacing_mut().item_spacing = vec2(6.0, 5.0);

    c.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.label(RichText::new(tr(lang, "出口 IP", "Exit IP")).size(12.0).color(p.on_surface_variant));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let tip = tr(lang, "重新检测出口 IP", "Probe exit IP again");
            if small_icon_button(ui, ph::ARROWS_CLOCKWISE, p.on_surface_variant, hover_bg(p, dark), dark)
                .on_hover_text(tip)
                .clicked()
            {
                if running {
                    state.ip_probe = Some(IpProbe::trigger(cx.now_ms, snap));
                    cx.engine.probe_outbound_ip(None);
                } else {
                    cx.actions.push(AppAction::Toast {
                        text: tr(lang, "核心未运行，无法检测出口 IP", "Core is not running; cannot probe exit IP").to_string(),
                        level: NoticeLevel::Info,
                    });
                }
            }
        });
    });

    let text_w = inner.width();
    let probing = snap.outbound_probing || state.ip_probe.is_some();
    if probing {
        c.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            components::spinner(ui);
            ui.label(RichText::new(tr(lang, "检测中…", "Probing…")).size(15.0).color(p.on_surface_variant));
        });
    } else if let Some(info) = &snap.outbound_ip {
        if info.ip.trim().is_empty() {
            c.label(RichText::new("—").size(17.0).color(p.on_surface_variant));
        } else {
            let galley = ellipsize(&c, &info.ip, 17.0, p.on_surface, text_w);
            let (r, resp) = c.allocate_exact_size(vec2(galley.size().x, 24.0), Sense::hover());
            c.painter()
                .galley(pos2(r.left(), r.center().y - galley.size().y * 0.5), galley, p.on_surface);
            let _ = resp.on_hover_text(&info.ip);
        }
        if let Some(host) = url_host(&info.url) {
            let text = format!("{} {}", tr(lang, "经由", "via"), host);
            c.add(Label::new(RichText::new(text).size(11.0).color(p.on_surface_variant)).truncate());
        }
        if !info.chains.is_empty() {
            let chain = info.chains.join(" → ");
            let galley = ellipsize(&c, &chain, 11.5, p.on_surface_variant, text_w);
            let (r, resp) = c.allocate_exact_size(vec2(galley.size().x, 16.0), Sense::hover());
            c.painter()
                .galley(pos2(r.left(), r.center().y - galley.size().y * 0.5), galley, p.on_surface_variant);
            let _ = resp.on_hover_text(format!("{}: {}", tr(lang, "链路", "Chain"), chain));
        }
    } else if let Some(err) = snap.outbound_probe_error.as_deref().filter(|_| running) {
        // Failed probe: same two-line footprint as the placeholder so the hero
        // keeps its height; the raw reason lives in the hover tooltip.
        let raw = err.trim();
        let raw = if raw.is_empty() {
            tr(lang, "检测服务不可达", "Probe service unreachable")
        } else {
            raw
        };
        let tooltip = truncate_chars(raw, 360);
        c.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            let icon = ui.label(RichText::new(ph::WARNING_CIRCLE).size(15.0).color(p.error));
            let _ = icon.on_hover_ui(|ui| error_tooltip(ui, &tooltip, p));
            let title = ui.label(
                RichText::new(tr(lang, "检测失败", "Probe failed"))
                    .size(15.0)
                    .color(p.error),
            );
            let _ = title.on_hover_ui(|ui| error_tooltip(ui, &tooltip, p));
        });
        let hint = tr(lang, "检测服务不可达，点击刷新重试", "Probe service unreachable; refresh to retry");
        let hint = c.add(Label::new(RichText::new(hint).size(11.0).color(p.on_surface_variant)).truncate());
        let _ = hint.on_hover_ui(|ui| error_tooltip(ui, &tooltip, p));
    } else {
        let title = if running {
            tr(lang, "尚未检测", "Not probed yet")
        } else {
            tr(lang, "未连接", "Not connected")
        };
        c.label(RichText::new(title).size(15.0).color(mix(p.on_surface, p.on_surface_variant, 0.55)));
        let hint = if running {
            tr(lang, "点击刷新以获取出口 IP", "Refresh to probe the exit IP")
        } else {
            tr(lang, "连接后将自动检测", "Probed automatically once connected")
        };
        c.add(Label::new(RichText::new(hint).size(11.0).color(p.on_surface_variant)).truncate());
    }

    // Latency row stays in the normal top-down flow below the chain.
    if let Some(info) = &snap.outbound_ip {
        if info.delay_ms > 0 {
            c.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(RichText::new(tr(lang, "延迟", "Latency")).size(11.0).color(p.on_surface_variant));
                let _ = components::delay_badge(ui, DelayStatus::Ok(info.delay_ms), lang);
            });
        }
    }
}

fn status_pill_colors(
    cs: ConnState,
    p: &Palette,
    dark: bool,
    lang: Lang,
) -> (&'static str, Color32, Color32, Color32) {
    let accent = state_accent(cs, p);
    let fg = if dark {
        mix(accent, Color32::WHITE, 0.62)
    } else {
        mix(accent, Color32::BLACK, 0.45)
    };
    let bg = alpha(accent, if dark { 0.20 } else { 0.14 });
    let label = match cs {
        ConnState::Running => tr(lang, "运行中", "Running"),
        ConnState::Connecting => tr(lang, "连接中", "Connecting"),
        ConnState::Failed => tr(lang, "启动失败", "Failed"),
        ConnState::Stopped => tr(lang, "已停止", "Stopped"),
    };
    (label, fg, bg, accent)
}

fn outbound_row(ui: &mut Ui, view: &OutboundView, row_w: f32, p: &Palette, lang: Lang) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let label = tr(lang, "当前出口", "Exit node");
        ui.label(RichText::new(label).size(12.5).color(p.on_surface_variant));
        let label_w = text_width(ui, label, 12.5);
        let hint_w = view
            .hint
            .as_ref()
            .map(|h| text_width(ui, h, 12.0) + 8.0)
            .unwrap_or(0.0);
        let badge_w = if view.delay.is_some() || view.testing { 88.0 } else { 0.0 };
        let name_max = (row_w - label_w - 16.0 - badge_w - hint_w).max(60.0);
        let galley = ellipsize(ui, &view.name, 14.5, view.color, name_max);
        let (nrect, nresp) = ui.allocate_exact_size(vec2(galley.size().x, 22.0), Sense::hover());
        ui.painter()
            .galley(pos2(nrect.left(), nrect.center().y - galley.size().y * 0.5), galley, view.color);
        let _ = nresp.on_hover_text(&view.name);
        if view.testing {
            components::spinner(ui);
        }
        if let Some(st) = view.delay {
            let _ = components::delay_badge(ui, st, lang);
        }
        if let Some(h) = &view.hint {
            let _ = ui.label(RichText::new(h).size(12.0).color(p.on_surface_variant));
        }
    });
}

/// Persistent warning strip shown while the engine reports non-fatal faults
/// (for example TUN enabled without privileges). Toasts expire; this stays as
/// long as `EngineStatus::faults` is non-empty.
fn fault_banner(ui: &mut Ui, faults: &[String], p: &Palette, lang: Lang) {
    let width = ui.available_width();
    let height = 36.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let painter = ui.painter_at(rect);
    let radius = 12.0;
    painter.rect_filled(rect, radius, p.warning_container);
    painter.rect_stroke(
        rect,
        radius,
        Stroke::new(1.0, alpha(p.warning, 0.35)),
        StrokeKind::Inside,
    );

    let inner = rect.shrink2(vec2(12.0, 0.0));
    let icon_size = 16.0;
    let icon_center = pos2(inner.left() + icon_size * 0.5, rect.center().y);
    let icon_galley = painter.layout_no_wrap(ph::WARNING.to_owned(), theme::icon(icon_size), p.warning);
    painter.galley(
        pos2(icon_center.x - icon_galley.size().x * 0.5, icon_center.y - icon_galley.size().y * 0.5),
        icon_galley,
        p.warning,
    );

    let title = tr(lang, "部分服务未生效", "Some services failed");
    let title_galley = painter.layout_no_wrap(title.to_owned(), theme::bold(12.5), p.on_warning_container);
    let title_x = inner.left() + icon_size + 8.0;
    painter.galley(
        pos2(title_x, rect.center().y - title_galley.size().y * 0.5),
        title_galley.clone(),
        p.on_warning_container,
    );

    let detail = faults.join("; ");
    let detail_x = title_x + title_galley.size().x + 8.0;
    let detail_max = (inner.right() - detail_x).max(40.0);
    let detail_galley = ellipsize(ui, &detail, 12.5, p.on_warning_container, detail_max);
    painter.galley(
        pos2(detail_x, rect.center().y - detail_galley.size().y * 0.5),
        detail_galley,
        p.on_warning_container,
    );

    let _ = resp.on_hover_ui(|ui| {
        ui.set_max_width(440.0);
        ui.label(RichText::new(title).size(12.0).strong().color(p.on_surface));
        for fault in faults {
            ui.label(RichText::new(fault.as_str()).size(12.0).color(p.on_surface_variant));
        }
    });
}

// ---------------------------------------------------------------------------
// Traffic card
// ---------------------------------------------------------------------------

fn traffic_card(ui: &mut Ui, cx: &mut PageCtx, snap: &EngineSnapshot, p: &Palette, lang: Lang) {
    components::card(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 10.0;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.label(
                RichText::new(tr(lang, "实时流量", "Live traffic"))
                    .size(15.0)
                    .color(p.on_surface)
                    .strong(),
            );
            ui.add_space(4.0);
            legend_dot(ui, p.chart_down, tr(lang, "下载", "Download"), p);
            legend_dot(ui, p.chart_up, tr(lang, "上传", "Upload"), p);
            // Two stats side by side in their own fixed LTR block: nesting a
            // vertical inside the RTL parent would hand it a left-anchored rect
            // and overlap the two columns.
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.allocate_ui_with_layout(
                    vec2(232.0, 44.0),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 16.0;
                        speed_stat(
                            ui,
                            ph::ARROW_DOWN,
                            tr(lang, "下载", "Download"),
                            &components::format_speed(snap.traffic.down),
                            p.chart_down,
                            p,
                        );
                        speed_stat(
                            ui,
                            ph::ARROW_UP,
                            tr(lang, "上传", "Upload"),
                            &components::format_speed(snap.traffic.up),
                            p.chart_up,
                            p,
                        );
                    },
                );
            });
        });

        if snap.traffic_history.len() >= 2 {
            let (first, _) = snap.traffic_history.as_slices();
            components::traffic_chart(ui, first, 132.0);
        } else {
            empty_chart(ui, 132.0, p, lang);
        }

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            total_stat(
                ui,
                tr(lang, "累计下载", "Total download"),
                &components::format_bytes(snap.traffic.total_down),
                p.chart_down,
                p.on_surface,
                p,
            );
            total_stat(
                ui,
                tr(lang, "累计上传", "Total upload"),
                &components::format_bytes(snap.traffic.total_up),
                p.chart_up,
                p.on_surface,
                p,
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if components::text_button(ui, tr(lang, "重置流量", "Reset"), Some(ph::ARROW_COUNTER_CLOCKWISE)).clicked() {
                    cx.engine.reset_traffic();
                }
            });
        });
    });
}

fn legend_dot(ui: &mut Ui, color: Color32, label: &str, p: &Palette) {
    let (rect, _) = ui.allocate_exact_size(vec2(8.0, 18.0), Sense::hover());
    ui.painter().circle_filled(rect.center(), 3.5, color);
    ui.label(RichText::new(label).size(11.5).color(p.on_surface_variant));
}

fn speed_stat(ui: &mut Ui, icon: &str, label: &str, value: &str, color: Color32, p: &Palette) {
    ui.allocate_ui_with_layout(vec2(108.0, 44.0), Layout::top_down(Align::Min), |ui| {
        ui.spacing_mut().item_spacing = vec2(4.0, 2.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            ui.label(RichText::new(icon).size(12.0).color(color));
            ui.label(RichText::new(label).size(11.5).color(p.on_surface_variant));
        });
        ui.label(RichText::new(value).size(17.0).color(p.on_surface).strong());
    });
}

fn total_stat(ui: &mut Ui, label: &str, value: &str, color: Color32, value_color: Color32, p: &Palette) {
    let (rect, _) = ui.allocate_exact_size(vec2(8.0, 16.0), Sense::hover());
    ui.painter().circle_filled(rect.center(), 3.0, color);
    ui.label(RichText::new(label).size(12.0).color(p.on_surface_variant));
    ui.label(RichText::new(value).size(13.0).color(value_color).strong());
}

fn empty_chart(ui: &mut Ui, height: f32, p: &Palette, lang: Lang) {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let painter = ui.painter_at(rect);
    let r = rect.shrink2(vec2(4.0, 8.0));
    for i in 0..4 {
        let y = r.top() + r.height() * (i as f32 / 3.0);
        painter.line_segment(
            [pos2(r.left(), y), pos2(r.right(), y)],
            Stroke::new(1.0, alpha(p.outline_variant, 0.35)),
        );
    }
    painter.text(
        r.center(),
        Align2::CENTER_CENTER,
        tr(lang, "正在采集流量数据…", "Collecting traffic samples…"),
        FontId::proportional(12.5),
        p.on_surface_variant,
    );
}

// ---------------------------------------------------------------------------
// Stats row
// ---------------------------------------------------------------------------

fn stats_row(ui: &mut Ui, snap: &EngineSnapshot, p: &Palette, lang: Lang, dark: bool) {
    let width = ui.available_width();
    let gap = 12.0;
    let tile_w = ((width - gap * 3.0) / 4.0).max(140.0);
    let tile_h = 108.0;
    let since = tr(lang, "自核心启动以来", "Since core start").to_string();
    let groups_sub = if snap.proxy_groups.groups.is_empty() {
        tr(lang, "尚未加载代理组", "No groups loaded").to_string()
    } else {
        format!(
            "{} {} {}",
            snap.proxy_groups.groups.len(),
            tr(lang, "个分组", "groups"),
            tr(lang, "已加载", "loaded")
        )
    };
    let tiles = [
        (
            ph::PLUGS,
            tr(lang, "活跃连接", "Active connections"),
            snap.conn_stats.open.to_string(),
            format!("UDP {} · NAT {}", snap.conn_stats.udp_flows, snap.conn_stats.nat_slots),
            p.primary,
        ),
        (
            ph::ARROW_UP,
            tr(lang, "累计上传", "Total upload"),
            components::format_bytes(snap.traffic.total_up),
            since.clone(),
            p.chart_up,
        ),
        (
            ph::ARROW_DOWN,
            tr(lang, "累计下载", "Total download"),
            components::format_bytes(snap.traffic.total_down),
            since,
            p.chart_down,
        ),
        (
            ph::SHARE_NETWORK,
            tr(lang, "代理节点", "Proxy nodes"),
            snap.proxy_groups.nodes.len().to_string(),
            groups_sub,
            p.success,
        ),
    ];

    let (row_rect, _) = ui.allocate_exact_size(vec2(width, tile_h), Sense::hover());
    for (i, (icon, label, value, sub, accent)) in tiles.iter().enumerate() {
        let x = row_rect.left() + i as f32 * (tile_w + gap);
        let rect = Rect::from_min_size(pos2(x, row_rect.top()), vec2(tile_w, tile_h));
        paint_card(ui, rect, p, dark);
        let inner = rect.shrink2(vec2(14.0, 12.0));
        let mut c = child(ui, ("dash-stat", i), inner, Layout::top_down(Align::Min));
        c.spacing_mut().item_spacing = vec2(6.0, 4.0);

        let row_rect = c.allocate_exact_size(vec2(inner.width(), 28.0), Sense::hover()).0;
        let chip_rect = Rect::from_min_size(row_rect.min, vec2(28.0, 28.0));
        let chip_painter = ui.painter_at(inner);
        chip_painter.rect_filled(chip_rect, 9.0, alpha(*accent, if dark { 0.20 } else { 0.14 }));
        let ic = chip_painter.layout_no_wrap(icon.to_string(), FontId::proportional(15.0), *accent);
        chip_painter.galley(
            pos2(
                chip_rect.center().x - ic.size().x * 0.5,
                chip_rect.center().y - ic.size().y * 0.5,
            ),
            ic,
            *accent,
        );
        let label_rect = Rect::from_min_max(
            pos2(row_rect.left() + 36.0, row_rect.top()),
            pos2(row_rect.right(), row_rect.bottom()),
        );
        let mut lc = child(ui, ("dash-stat-label", i), label_rect, Layout::left_to_right(Align::Center));
        lc.add(Label::new(RichText::new(*label).size(12.5).color(p.on_surface_variant)).truncate());
        c.add(Label::new(RichText::new(value).size(23.0).color(p.on_surface).strong()).truncate());
        c.add(Label::new(RichText::new(sub).size(11.5).color(p.on_surface_variant)).truncate());
    }
}

// ---------------------------------------------------------------------------
// Bottom row: profile summary + quick proxies
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn bottom_row(
    ui: &mut Ui,
    cx: &mut PageCtx,
    state: &mut State,
    snap: &EngineSnapshot,
    profile: Option<&Profile>,
    p: &Palette,
    lang: Lang,
    dark: bool,
) {
    let width = ui.available_width();
    let gap = 16.0;
    if width >= 760.0 {
        let lw = (width - gap) * 0.56;
        let rw = width - gap - lw;
        let left = Rect::from_min_size(ui.cursor().min, vec2(lw, BOTTOM_H));
        let right_rect = Rect::from_min_size(pos2(left.right() + gap, left.top()), vec2(rw, BOTTOM_H));
        let _ = ui.allocate_rect(left, Sense::hover());
        let _ = ui.allocate_rect(right_rect, Sense::hover());
        profile_card(ui, left, cx, profile, p, lang, dark);
        preview_card(ui, right_rect, cx, state, snap, p, lang, dark);
    } else {
        let left = Rect::from_min_size(ui.cursor().min, vec2(width, BOTTOM_H));
        let _ = ui.allocate_rect(left, Sense::hover());
        profile_card(ui, left, cx, profile, p, lang, dark);
        let right_rect = Rect::from_min_size(pos2(left.left(), left.bottom() + 16.0), vec2(width, BOTTOM_H));
        let _ = ui.allocate_rect(right_rect, Sense::hover());
        preview_card(ui, right_rect, cx, state, snap, p, lang, dark);
    }
}

fn profile_card(ui: &mut Ui, rect: Rect, cx: &mut PageCtx, profile: Option<&Profile>, p: &Palette, lang: Lang, dark: bool) {
    paint_card(ui, rect, p, dark);
    let inner = rect.shrink(18.0);
    let mut c = child(ui, "dash-profile", inner, Layout::top_down(Align::Min));
    c.spacing_mut().item_spacing = vec2(8.0, 9.0);

    c.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        ui.label(
            RichText::new(tr(lang, "当前配置", "Current profile"))
                .size(15.0)
                .color(p.on_surface)
                .strong(),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if components::text_button(ui, tr(lang, "管理配置", "Manage"), Some(ph::ARROW_RIGHT)).clicked() {
                cx.actions.push(AppAction::SwitchPage(Page::Profiles));
            }
        });
    });

    let Some(pr) = profile else {
        components::empty_state(
            &mut c,
            ph::STACK,
            tr(lang, "尚未选择配置", "No profile selected"),
            tr(lang, "选择或导入一份配置后即可连接", "Choose or import a profile to connect"),
        );
        c.vertical_centered(|ui| {
            if components::tonal_button(ui, tr(lang, "前往配置", "Go to profiles"), Some(ph::STACK)).clicked() {
                cx.actions.push(AppAction::SwitchPage(Page::Profiles));
            }
        });
        return;
    };

    let kind_label = match pr.kind {
        ProfileType::Url => tr(lang, "订阅", "Subscription"),
        ProfileType::File => tr(lang, "本地", "Local"),
        ProfileType::Custom => tr(lang, "自定义", "Custom"),
    };
    let (kind_fg, kind_bg) = if pr.kind == ProfileType::Url {
        tone_colors(BadgeTone::Primary, p, dark)
    } else {
        tone_colors(BadgeTone::Neutral, p, dark)
    };
    title_with_badge(&mut c, &pr.label, 20.0, p.on_surface, inner.width(), Some((kind_label, kind_fg, kind_bg)));

    let updated = if pr.last_update > 0 {
        format!("{} {}", tr(lang, "更新于", "Updated"), relative_time(pr.last_update, lang))
    } else {
        tr(lang, "尚未更新", "Never updated").to_string()
    };
    c.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.label(RichText::new(ph::CLOCK).size(12.5).color(p.on_surface_variant));
        let resp = ui.label(RichText::new(&updated).size(12.5).color(p.on_surface_variant));
        if pr.last_update > 0 {
            let _ = resp.on_hover_text(format_datetime(pr.last_update));
        }
        if pr.kind == ProfileType::Url {
            if let Some(host) = url_host(&pr.url) {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add(Label::new(RichText::new(host).size(11.5).color(p.on_surface_variant)).truncate());
                });
            }
        }
    });

    match &pr.subscription_info {
        Some(info) if info.total > 0 => {
            let used = info.upload.saturating_add(info.download);
            let ratio = used as f64 / info.total as f64;
            let frac = ratio.clamp(0.0, 1.0) as f32;
            let pct = (ratio * 100.0).round() as i64;
            let over = used >= info.total;
            let bar_color = if over {
                p.error
            } else if frac > 0.85 {
                p.warning
            } else {
                p.primary
            };
            c.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(RichText::new(tr(lang, "流量使用", "Usage")).size(12.5).color(p.on_surface_variant));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new(format!("{pct}%")).size(12.5).color(bar_color).strong());
                });
            });
            progress_bar(&mut c, inner.width(), frac, bar_color, p);
            let remain = info.total.saturating_sub(used);
            c.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.label(
                    RichText::new(format!(
                        "{} {} / {}",
                        tr(lang, "已用", "Used"),
                        components::format_bytes(used),
                        components::format_bytes(info.total)
                    ))
                    .size(12.0)
                    .color(p.on_surface_variant),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if over {
                        ui.label(RichText::new(tr(lang, "已超出套餐流量", "Over quota")).size(12.0).color(p.error));
                    } else {
                        ui.label(
                            RichText::new(format!(
                                "{} {}",
                                tr(lang, "剩余", "Left"),
                                components::format_bytes(remain)
                            ))
                            .size(12.0)
                            .color(p.on_surface_variant),
                        );
                    }
                });
            });
        }
        Some(_) => {
            c.add(
                Label::new(
                    RichText::new(tr(lang, "订阅未提供流量额度信息", "Subscription reports no traffic quota"))
                        .size(12.0)
                        .color(p.on_surface_variant),
                )
                .truncate(),
            );
        }
        None => {
            c.add(
                Label::new(
                    RichText::new(tr(lang, "本地配置不提供流量与到期信息", "Local profiles carry no usage or expiry data"))
                        .size(12.0)
                        .color(p.on_surface_variant),
                )
                .truncate(),
            );
        }
    }

    let mut expiry: Option<(String, Color32)> = None;
    if let Some(info) = &pr.subscription_info {
        let now = now_secs();
        if info.expire <= 0 {
            expiry = Some((tr(lang, "长期有效", "No expiry").to_string(), p.on_surface_variant));
        } else if info.expire <= now {
            let date = format_date(info.expire);
            expiry = Some((format!("{} {}", tr(lang, "已于", "Expired on"), date), p.error));
        } else {
            let date = format_date(info.expire);
            let days = (info.expire - now + 86_399) / 86_400;
            let text = if crate::i18n::is_zh(lang) {
                format!("到期 {}（剩余 {} 天）", date, days)
            } else {
                format!("Expires {} ({} days left)", date, days)
            };
            expiry = Some((text, p.on_surface_variant));
        }
    }
    if let Some((text, color)) = expiry {
        c.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.label(RichText::new(ph::CALENDAR).size(12.5).color(p.on_surface_variant));
            ui.add(Label::new(RichText::new(text).size(12.5).color(color)).truncate());
        });
    }

    c.with_layout(Layout::bottom_up(Align::Min), |ui| {
        ui.horizontal(|ui| {
            let label = if pr.kind == ProfileType::Url {
                tr(lang, "更新订阅", "Update subscription")
            } else {
                tr(lang, "管理配置", "Manage profiles")
            };
            let icon = if pr.kind == ProfileType::Url {
                ph::ARROWS_CLOCKWISE
            } else {
                ph::STACK
            };
            if components::outlined_button(ui, label, Some(icon)).clicked() {
                if pr.kind == ProfileType::Url {
                    cx.actions.push(AppAction::RefreshProfile(pr.id));
                } else {
                    cx.actions.push(AppAction::SwitchPage(Page::Profiles));
                }
            }
        });
    });
}

#[allow(clippy::too_many_arguments)]
fn preview_card(
    ui: &mut Ui,
    rect: Rect,
    cx: &mut PageCtx,
    state: &mut State,
    snap: &EngineSnapshot,
    p: &Palette,
    lang: Lang,
    dark: bool,
) {
    paint_card(ui, rect, p, dark);
    let inner = rect.shrink(18.0);
    let mut c = child(ui, "dash-preview", inner, Layout::top_down(Align::Min));
    c.spacing_mut().item_spacing = vec2(8.0, 8.0);

    let group = primary_group(snap);
    let group_name = group.map(|g| g.name.clone()).unwrap_or_default();
    let base_now = group.and_then(|g| group_selection(snap, g)).map(str::to_owned);

    c.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        ui.label(
            RichText::new(tr(lang, "快捷代理", "Quick proxies"))
                .size(15.0)
                .color(p.on_surface)
                .strong(),
        );
        if !group_name.is_empty() {
            let avail = (ui.available_width() - 80.0).max(40.0);
            let galley = ellipsize(ui, &format!("· {group_name}"), 12.0, p.on_surface_variant, avail);
            let (r, resp) = ui.allocate_exact_size(vec2(galley.size().x, 18.0), Sense::hover());
            ui.painter()
                .galley(pos2(r.left(), r.center().y - galley.size().y * 0.5), galley, p.on_surface_variant);
            let _ = resp.on_hover_text(&group_name);
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if components::text_button(ui, tr(lang, "查看全部", "View all"), Some(ph::ARROW_RIGHT)).clicked() {
                cx.actions.push(AppAction::SwitchPage(Page::Proxies));
            }
        });
    });

    let Some(g) = group else {
        components::empty_state(
            &mut c,
            ph::SHARE_NETWORK,
            tr(lang, "暂无代理组", "No proxy groups yet"),
            tr(lang, "应用配置并启动核心后即可查看代理节点", "Apply a profile and start the core to see nodes"),
        );
        return;
    };

    let pending_owned: Option<(String, String)> = state
        .pending_select
        .as_ref()
        .filter(|(pg, _, _, _)| *pg == g.name)
        .map(|(pg, n, _, _)| (pg.clone(), n.clone()));
    let pending_ref: Option<(&str, &str)> = pending_owned
        .as_ref()
        .map(|(pg, n)| (pg.as_str(), n.as_str()));
    let current = effective_now(snap, g, pending_ref).unwrap_or("");
    let is_group_name = |name: &str| snap.proxy_groups.groups.iter().any(|gg| gg.name == name);

    let mut nodes: Vec<&str> = Vec::new();
    for name in g.all.iter().flatten() {
        if is_group_name(name) || nodes.contains(&name.as_str()) {
            continue;
        }
        if !current.is_empty() && name == current {
            continue;
        }
        nodes.push(name.as_str());
        if nodes.len() >= 4 {
            break;
        }
    }
    if !current.is_empty() && !nodes.contains(&current) && !is_group_name(current) {
        nodes.insert(0, current);
        nodes.truncate(4);
    }

    if nodes.is_empty() {
        components::empty_state(
            &mut c,
            ph::SHARE_NETWORK,
            tr(lang, "该分组暂无可用节点", "No nodes in this group"),
            tr(lang, "请检查配置或稍后重试", "Check the profile or try again"),
        );
        return;
    }

    let row_h = 50.0;
    for node in nodes {
        let selected = !current.is_empty() && node == current;
        let (rect, resp) = c.allocate_exact_size(vec2(inner.width(), row_h), Sense::click());
        let row_painter = ui.painter_at(rect);
        let radius = 12.0;
        let hovered = resp.hovered();
        if selected {
            row_painter.rect_filled(rect, radius, alpha(p.primary, if dark { 0.14 } else { 0.09 }));
            row_painter.rect_stroke(rect, radius, Stroke::new(1.2, p.primary), StrokeKind::Inside);
        } else if hovered {
            row_painter.rect_filled(rect, radius, hover_bg(p, dark));
        }

        let marker_c = pos2(rect.left() + 16.0, rect.center().y);
        if selected {
            row_painter.circle_filled(marker_c, 9.0, p.primary);
            let check = row_painter.layout_no_wrap(ph::CHECK.to_string(), FontId::proportional(10.5), p.on_primary);
            row_painter.galley(
                pos2(marker_c.x - check.size().x * 0.5, marker_c.y - check.size().y * 0.5),
                check,
                p.on_primary,
            );
        } else {
            row_painter.circle_stroke(marker_c, 8.0, Stroke::new(1.5, alpha(p.outline, 0.9)));
        }

        // Right-hand badge slot is measured first so the name can claim the rest.
        let status = snap
            .proxy_states
            .get(node)
            .map(|s| s.delay_status())
            .unwrap_or(DelayStatus::Untested);
        let testing = snap.testing.contains(node);
        let badge_w = 86.0;
        let name_left = rect.left() + 34.0;
        let name_max = (rect.right() - 14.0 - badge_w - 10.0 - name_left).max(40.0);
        let galley = ellipsize(ui, node, 13.5, p.on_surface, name_max);
        row_painter.galley(
            pos2(name_left, rect.center().y - galley.size().y * 0.5),
            galley,
            p.on_surface,
        );

        let badge_rect = Rect::from_min_max(pos2(rect.right() - 12.0 - 76.0, rect.top()), pos2(rect.right() - 12.0, rect.bottom()));
        let mut bc = child(ui, ("preview-badge", node), badge_rect, Layout::right_to_left(Align::Center));
        bc.spacing_mut().item_spacing.x = 4.0;
        if testing {
            components::spinner(&mut bc);
        } else {
            let _ = components::delay_badge(&mut bc, status, lang);
        }

        if resp.clicked() && !selected {
            state.pending_select = Some((g.name.clone(), node.to_string(), base_now.clone(), cx.now_ms));
            cx.engine.select_proxy(&g.name, node);
        }
        let tip = if selected {
            tr(lang, "当前选中", "Currently selected").to_string()
        } else {
            format!("{}: {}", tr(lang, "切换到", "Switch to"), node)
        };
        let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tip);
        let _ = resp;
    }
}

// ---------------------------------------------------------------------------
// Small shared helpers
// ---------------------------------------------------------------------------

fn paint_card(ui: &Ui, rect: Rect, p: &Palette, dark: bool) {
    let painter = ui.painter_at(rect);
    let radius = 18.0;
    painter.rect_filled(rect, radius, p.card);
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

fn child(ui: &mut Ui, id: impl std::hash::Hash + std::fmt::Debug, rect: Rect, layout: Layout) -> Ui {
    ui.new_child(UiBuilder::new().id_salt(id).max_rect(rect).layout(layout))
}

fn progress_bar(ui: &mut Ui, width: f32, frac: f32, color: Color32, p: &Palette) {
    let h = 8.0;
    let (rect, _) = ui.allocate_exact_size(vec2(width, h), Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 4.0, alpha(p.on_surface, 0.09));
    let frac = frac.clamp(0.0, 1.0);
    if frac > 0.0 {
        let fill_w = (rect.width() * frac).max(4.0);
        let fill = Rect::from_min_size(rect.min, vec2(fill_w, rect.height()));
        painter.rect_filled(fill, 4.0, color);
    }
}

/// A compact pill with an optional status dot.
fn pill(ui: &mut Ui, text: &str, fg: Color32, bg: Color32, dot: Option<Color32>) -> egui::Response {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), FontId::proportional(11.5), fg);
    let dot_w = if dot.is_some() { 13.0 } else { 0.0 };
    let w = galley.size().x + 20.0 + dot_w;
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 24.0), Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 12.0, bg);
    let mut x = rect.left() + 10.0;
    if let Some(c) = dot {
        painter.circle_filled(pos2(x + 3.5, rect.center().y), 3.5, c);
        x += 13.0;
    }
    painter.galley(pos2(x, rect.center().y - galley.size().y * 0.5), galley, fg);
    resp
}

fn small_icon_button(ui: &mut Ui, icon: &str, color: Color32, hover_bg: Color32, _dark: bool) -> egui::Response {
    let size = 26.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(size, size), Sense::click());
    let painter = ui.painter_at(rect);
    if resp.hovered() {
        painter.rect_filled(rect, 8.0, hover_bg);
    }
    let galley = painter.layout_no_wrap(icon.to_string(), FontId::proportional(14.0), color);
    painter.galley(
        pos2(rect.center().x - galley.size().x * 0.5, rect.center().y - galley.size().y * 0.5),
        galley,
        color,
    );
    resp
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

fn title_with_badge(
    ui: &mut Ui,
    title: &str,
    size: f32,
    color: Color32,
    max_w: f32,
    badge: Option<(&str, Color32, Color32)>,
) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let badge_w = badge
            .as_ref()
            .map(|(t, _, _)| text_width(ui, t, 11.5) + 20.0)
            .unwrap_or(0.0);
        let name_max = (max_w - badge_w - 8.0).max(40.0);
        let galley = ellipsize(ui, title, size, color, name_max);
        let h = (size + 10.0).max(galley.size().y);
        let (rect, resp) = ui.allocate_exact_size(vec2(galley.size().x, h), Sense::hover());
        ui.painter()
            .galley(pos2(rect.left(), rect.center().y - galley.size().y * 0.5), galley, color);
        let _ = resp.on_hover_text(title);
        if let Some((text, fg, bg)) = badge {
            let _ = pill(ui, text, fg, bg, None);
        }
    });
}

fn hover_bg(p: &Palette, dark: bool) -> Color32 {
    let a = if dark { HOVER_BG_DARK } else { HOVER_BG_LIGHT };
    if dark {
        alpha(Color32::WHITE, a)
    } else {
        alpha(p.on_surface, a)
    }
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

fn paint_rounded_gradient(painter: &egui::Painter, rect: Rect, radius: f32, color_at: impl Fn(egui::Pos2) -> Color32) {
    let mut mesh = egui::epaint::Mesh::default();
    let center = rect.center();
    mesh.colored_vertex(center, color_at(center));
    let r = radius.min(rect.width() * 0.5).min(rect.height() * 0.5);
    let corners = [
        (pos2(rect.left() + r, rect.top() + r), std::f32::consts::PI, 1.5 * std::f32::consts::PI),
        (pos2(rect.right() - r, rect.top() + r), 1.5 * std::f32::consts::PI, 2.0 * std::f32::consts::PI),
        (pos2(rect.right() - r, rect.bottom() - r), 0.0, 0.5 * std::f32::consts::PI),
        (pos2(rect.left() + r, rect.bottom() - r), 0.5 * std::f32::consts::PI, std::f32::consts::PI),
    ];
    let segments = 6;
    let mut ring: Vec<egui::Pos2> = Vec::new();
    for (c, a0, a1) in corners {
        for i in 0..=segments {
            let a = a0 + (a1 - a0) * i as f32 / segments as f32;
            ring.push(pos2(c.x + r * a.cos(), c.y + r * a.sin()));
        }
    }
    for pt in &ring {
        mesh.colored_vertex(*pt, color_at(*pt));
    }
    let n = ring.len() as u32;
    for i in 0..n {
        mesh.add_triangle(0, 1 + i, 1 + (i + 1) % n);
    }
    painter.add(Shape::mesh(mesh));
}

/// Tooltip body for a failed exit-IP probe: wrapped raw engine error.
fn error_tooltip(ui: &mut Ui, raw: &str, p: &Palette) {
    ui.set_max_width(400.0);
    ui.label(RichText::new(raw).size(12.0).color(p.on_surface));
}

/// Truncate on char boundaries, marking the cut with an ellipsis.
fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push('…');
    out
}

fn ellipsize(ui: &Ui, text: &str, size: f32, color: Color32, max_w: f32) -> Arc<egui::Galley> {
    let mut job = LayoutJob::single_section(
        text.to_owned(),
        TextFormat {
            font_id: FontId::proportional(size),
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
    ui.painter()
        .layout_no_wrap(text.to_owned(), FontId::proportional(size), Color32::WHITE)
        .size()
        .x
}

fn url_host(url: &str) -> Option<String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return None;
    }
    let rest = trimmed.split_once("://").map(|(_, r)| r).unwrap_or(trimmed);
    let host = rest.split('/').next().unwrap_or("").trim();
    if host.is_empty() {
        None
    } else {
        Some(host.to_string())
    }
}

fn relative_time(ts: i64, lang: Lang) -> String {
    let diff = now_secs() - ts;
    if diff < 0 {
        return format_datetime(ts);
    }
    if diff < 60 {
        return tr(lang, "刚刚", "just now").to_string();
    }
    if diff < 3600 {
        return format!("{} {}", diff / 60, tr(lang, "分钟前", "min ago"));
    }
    if diff < 86_400 {
        return format!("{} {}", diff / 3600, tr(lang, "小时前", "h ago"));
    }
    if diff < 30 * 86_400 {
        return format!("{} {}", diff / 86_400, tr(lang, "天前", "d ago"));
    }
    format_date(ts)
}

fn format_datetime(ts: i64) -> String {
    use chrono::TimeZone;
    match chrono::Local.timestamp_opt(ts, 0).single() {
        Some(dt) => dt.format("%Y-%m-%d %H:%M").to_string(),
        None => String::new(),
    }
}

fn format_date(ts: i64) -> String {
    use chrono::TimeZone;
    match chrono::Local.timestamp_opt(ts, 0).single() {
        Some(dt) => dt.format("%Y-%m-%d").to_string(),
        None => String::new(),
    }
}

#[cfg(test)]
mod conn_state_tests {
    use super::{ConnState, conn_state};
    use flclash_core::model::{EngineSnapshot, EngineState};

    fn snapshot(state: EngineState, connected: bool, applying: bool) -> EngineSnapshot {
        let mut snap = EngineSnapshot::default();
        snap.connected = connected;
        snap.applying = applying;
        snap.engine.state = state;
        snap
    }

    /// Regression (user report: after reopening the app it stayed on
    /// "正在连接/连接中" forever): a session that merely exists — e.g. spawned
    /// by a mode patch while the engine was stopped — must render as stopped,
    /// not as still connecting.
    #[test]
    fn a_connected_session_without_an_in_flight_apply_is_not_connecting() {
        let snap = snapshot(EngineState::Initialized, true, false);
        assert_eq!(conn_state(&snap), ConnState::Stopped);
        assert_eq!(
            conn_state(&snapshot(EngineState::Created, true, false)),
            ConnState::Stopped
        );
    }

    #[test]
    fn an_apply_or_start_in_flight_is_connecting() {
        assert_eq!(
            conn_state(&snapshot(EngineState::Created, false, true)),
            ConnState::Connecting
        );
        assert_eq!(
            conn_state(&snapshot(EngineState::Initialized, true, true)),
            ConnState::Connecting
        );
    }

    #[test]
    fn running_and_failed_take_precedence_over_applying() {
        assert_eq!(
            conn_state(&snapshot(EngineState::Running, true, true)),
            ConnState::Running
        );
        assert_eq!(
            conn_state(&snapshot(EngineState::Failed, true, false)),
            ConnState::Failed
        );
        assert_eq!(
            conn_state(&snapshot(EngineState::Failed, false, true)),
            ConnState::Failed
        );
    }
}
