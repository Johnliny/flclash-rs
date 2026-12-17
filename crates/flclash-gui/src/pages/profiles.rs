//! Profiles page: subscription cards with traffic / expiry summaries, the YAML
//! editor and the add / delete dialogs.
//!
//! Layout is a vertical scroll of cards. Card chrome and the subscription
//! summary are painted directly so the two-column card stays crisp at any
//! width; interactive widgets (action buttons, empty-state tiles) are regular
//! egui widgets layered on top of the painted surface.

mod dialogs;
mod fmt;

use std::time::Duration;

use eframe::egui::{
    self, Align, Align2, Color32, FontId, Layout, Rect, RichText, Sense, Ui, UiBuilder,
};
use egui_phosphor::regular as ic;
use flclash_core::model::{Lang, Profile, ProfileType, SubscriptionInfo};
use flclash_core::paths::Paths;

use crate::app::{AppAction, PageCtx};
use crate::components;
use crate::i18n::tr;
use crate::theme::{self, Palette};

pub use dialogs::AddTab;
use dialogs::{AddDialog, Editor};

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

/// Page state persisted across frames. `add_tab` and `edit_id` are the public
/// hooks the shell / demo automation uses to open a dialog from outside.
pub struct State {
    /// Open the add dialog on the given tab.
    pub add_tab: Option<AddTab>,
    /// Open the YAML editor for the profile with this id.
    pub edit_id: Option<i64>,
    add: Option<AddDialog>,
    editor: Option<Editor>,
    pending_delete: Option<i64>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            add_tab: None,
            edit_id: None,
            add: None,
            editor: None,
            pending_delete: None,
        }
    }
}

impl State {
    /// Close any open add / edit / delete dialog (used by demo automation and
    /// keyboard shortcuts). Pending `add_tab` / `edit_id` requests are cleared
    /// as well so no dialog opens on the next frame.
    pub fn close_dialogs(&mut self) {
        self.add_tab = None;
        self.edit_id = None;
        self.add = None;
        self.editor = None;
        self.pending_delete = None;
    }

    /// Open the delete confirmation dialog for the profile with this id (used
    /// by demo automation and keyboard shortcuts).
    pub fn ask_delete(&mut self, id: i64) {
        self.pending_delete = Some(id);
    }

    /// Re-open the YAML editor after a failed save: preserves the user's typed
    /// content and shows `error` inline, so a rejected edit is never lost. Any
    /// other open dialog (add / delete) is closed so only the editor shows.
    pub fn reopen_editor_with_error(
        &mut self,
        paths: &Paths,
        profiles: &[Profile],
        id: i64,
        content: String,
        error: String,
    ) {
        let profile = profiles
            .iter()
            .find(|p| p.id == id)
            .cloned()
            .unwrap_or(Profile {
                id,
                ..Profile::default()
            });
        self.add = None;
        self.pending_delete = None;
        self.add_tab = None;
        self.edit_id = None;
        self.editor = Some(dialogs::load_editor_with(paths, &profile, content, error));
    }
}

// ---------------------------------------------------------------------------
// Layout constants (8px grid)
// ---------------------------------------------------------------------------

const CARD_RADIUS: f32 = 16.0;
const CARD_PAD: f32 = 16.0;
const CARD_GAP: f32 = 12.0;
const ICON: f32 = 36.0;
const TEXT_GAP: f32 = 12.0;
const TITLE_ROW: f32 = 30.0;
const ROW: f32 = 20.0;
const ACTIONS_H: f32 = 36.0;
const ACTIONS_TOP: f32 = CARD_PAD + TITLE_ROW + 6.0 + ROW + 2.0 + ROW + 10.0;
const CARD_H: f32 = ACTIONS_TOP + ACTIONS_H + 14.0;

fn hover_tint(dark: bool) -> f32 {
    if dark {
        0.075
    } else {
        0.04
    }
}

fn card_height(profile: &Profile) -> f32 {
    let sub_h = profile
        .subscription_info
        .as_ref()
        .map(fmt::subscription_height)
        .unwrap_or(0.0);
    CARD_H.max(CARD_PAD * 2.0 + sub_h)
}

#[derive(Default)]
struct CardActions {
    apply: bool,
    refresh: bool,
    edit: bool,
    delete: bool,
}

impl CardActions {
    fn any(&self) -> bool {
        self.apply || self.refresh || self.edit || self.delete
    }
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

pub fn ui(ui: &mut Ui, cx: &mut PageCtx, state: &mut State) {
    let ctx = ui.ctx().clone();
    let pal = cx.theme.palette.clone();
    let lang = cx.lang;
    let dark = cx.dark;
    let zh = theme::is_zh(lang);
    let now_secs = cx.now_ms / 1000;
    let current_id = cx.settings.current_profile_id;
    let count = cx.profiles.len();

    // Dialog hooks set by the shell (demo automation, shortcuts).
    if let Some(tab) = state.add_tab.take() {
        state.add = Some(AddDialog::new(tab));
    }
    if let Some(id) = state.edit_id.take() {
        if let Some(profile) = cx.profiles.iter().find(|p| p.id == id) {
            state.editor = Some(dialogs::load_editor(cx.paths, profile));
        }
    }

    let subtitle = if zh {
        if count == 0 {
            tr(lang, "还没有配置，添加一个订阅开始使用", "").to_string()
        } else {
            format!("共 {count} 个配置 · 点击卡片切换当前配置")
        }
    } else if count == 0 {
        "No profiles yet — add a subscription to get started".to_string()
    } else if count == 1 {
        "1 profile · click a card to make it active".to_string()
    } else {
        format!("{count} profiles · click a card to make it active")
    };

    let mut open_add = false;
    components::page_header(
        ui,
        tr(lang, "配置", "Profiles"),
        Some(&subtitle),
        |ui| {
            if components::primary_button(ui, tr(lang, "添加配置", "Add profile"), Some(ic::PLUS))
                .clicked()
            {
                open_add = true;
            }
        },
    );
    if open_add {
        state.add = Some(AddDialog::new(AddTab::Url));
    }

    let mut empty_add: Option<AddTab> = None;
    let pending: Option<(i64, CardActions)> = {
        let profiles = cx.profiles;
        let mut pending: Option<(i64, CardActions)> = None;
        egui::ScrollArea::vertical()
            .id_salt("profiles-scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if profiles.is_empty() {
                    empty_state(ui, &pal, lang, dark, &mut empty_add);
                } else {
                    for (i, profile) in profiles.iter().enumerate() {
                        if i > 0 {
                            ui.add_space(CARD_GAP);
                        }
                        let acts = profile_card(
                            ui,
                            &pal,
                            lang,
                            dark,
                            now_secs,
                            profile,
                            current_id == Some(profile.id),
                        );
                        if acts.any() {
                            pending = Some((profile.id, acts));
                        }
                    }
                    ui.add_space(24.0);
                }
            });
        pending
    };
    if let Some(tab) = empty_add {
        state.add = Some(AddDialog::new(tab));
    }

    if let Some((id, acts)) = pending {
        if acts.apply {
            cx.actions.push(AppAction::ApplyProfile(id));
        }
        if acts.refresh {
            cx.actions.push(AppAction::RefreshProfile(id));
        }
        if acts.delete {
            state.pending_delete = Some(id);
        }
        if acts.edit {
            if let Some(profile) = cx.profiles.iter().find(|p| p.id == id) {
                state.editor = Some(dialogs::load_editor(cx.paths, profile));
            }
        }
    }

    dialogs::show_add(&ctx, state, lang, cx.actions);
    dialogs::show_editor(&ctx, state, cx.paths, lang, cx.now_ms, cx.actions);
    dialogs::show_delete(&ctx, state, cx.profiles, lang, cx.actions);

    // Keep relative "updated x ago" timestamps and expiry countdowns fresh.
    ctx.request_repaint_after(Duration::from_secs(20));
}

// ---------------------------------------------------------------------------
// Profile card
// ---------------------------------------------------------------------------

fn profile_card(
    ui: &mut Ui,
    pal: &Palette,
    lang: Lang,
    dark: bool,
    now_secs: i64,
    profile: &Profile,
    current: bool,
) -> CardActions {
    let mut actions = CardActions::default();
    let card_w = ui.available_width().max(360.0);
    let card_h = card_height(profile);
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(card_w, card_h), Sense::click());
    let clicked = resp.clicked();
    let hovered = resp.hovered();
    if !current {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    }

    let painter = ui.painter_at(rect);
    let card_bg = if current {
        fmt::mix(pal.card, pal.primary, if dark { 0.07 } else { 0.04 })
    } else if hovered {
        fmt::mix(pal.card, pal.on_surface, hover_tint(dark))
    } else {
        pal.card
    };
    painter.rect_filled(rect, CARD_RADIUS, card_bg);
    let stroke = if current {
        egui::Stroke::new(1.5, fmt::mix(card_bg, pal.primary, 0.6))
    } else if hovered {
        egui::Stroke::new(1.0, fmt::mix(card_bg, pal.primary, 0.3))
    } else {
        egui::Stroke::new(1.0, fmt::mix(card_bg, pal.outline_variant, 0.9))
    };
    painter.rect_stroke(rect, CARD_RADIUS, stroke, egui::StrokeKind::Inside);

    let card_left = rect.left();
    let card_top = rect.top();
    let inner_left = card_left + CARD_PAD;
    let inner_right = rect.right() - CARD_PAD;
    let inner_w = (inner_right - inner_left).max(120.0);

    // Left column: icon + text, with the subscription block on the right.
    let sub = profile.subscription_info.as_ref();
    let gap = 18.0;
    let sub_w = if sub.is_some() {
        (inner_w * 0.36).clamp(220.0, 320.0).min((inner_w - 200.0).max(0.0))
    } else {
        0.0
    };
    let left_w = if sub_w > 0.0 {
        (inner_w - sub_w - gap).max(160.0)
    } else {
        inner_w
    };
    let text_x = inner_left + ICON + TEXT_GAP;
    let text_w = (left_w - (ICON + TEXT_GAP)).max(40.0);

    // Type icon badge.
    let icon_rect = Rect::from_min_size(
        egui::pos2(inner_left, card_top + CARD_PAD),
        egui::vec2(ICON, ICON),
    );
    let accent = current || matches!(profile.kind, ProfileType::Url);
    let (icon_fill, icon_fg) = if accent {
        (fmt::mix(card_bg, pal.primary, 0.14), pal.primary)
    } else {
        (
            fmt::mix(card_bg, pal.on_surface, 0.08),
            pal.on_surface_variant,
        )
    };
    painter.rect_filled(icon_rect, 10.0, icon_fill);
    painter.text(
        icon_rect.center(),
        Align2::CENTER_CENTER,
        fmt::type_icon(profile.kind),
        FontId::proportional(19.0),
        icon_fg,
    );

    // Title row: label + type pill, current pill right-aligned.
    let title_cy = card_top + CARD_PAD + TITLE_ROW * 0.5;
    let title_font = FontId::proportional(16.5);
    let pill_font = FontId::proportional(11.0);
    let label = {
        let trimmed = profile.label.trim();
        if trimmed.is_empty() {
            tr(lang, "未命名配置", "Untitled profile").to_string()
        } else {
            trimmed.to_string()
        }
    };
    let type_text = fmt::type_label(profile.kind, lang);
    let type_pill_w = fmt::pill_width(ui, type_text, &pill_font, 7.0);
    let cur_text = format!("{} {}", ic::CHECK, tr(lang, "当前", "Current"));
    let cur_pill_w = if current {
        fmt::pill_width(ui, &cur_text, &pill_font, 8.0)
    } else {
        0.0
    };
    let reserve = type_pill_w + 8.0 + if current { cur_pill_w + 8.0 } else { 0.0 };
    let label_text = fmt::ellipsize(ui, &label, &title_font, (text_w - reserve).max(24.0));
    let label_w = fmt::paint_left(
        ui,
        egui::pos2(text_x, title_cy),
        &label_text,
        &title_font,
        pal.on_surface,
    );
    let (type_fill, type_fg) = if matches!(profile.kind, ProfileType::Url) {
        (fmt::mix(card_bg, pal.primary, 0.16), pal.primary)
    } else {
        (
            fmt::mix(card_bg, pal.on_surface, 0.09),
            pal.on_surface_variant,
        )
    };
    fmt::paint_pill(
        ui,
        text_x + label_w + 8.0,
        title_cy,
        type_text,
        &pill_font,
        type_fill,
        type_fg,
        20.0,
        7.0,
        6.0,
    );
    if current {
        fmt::paint_pill_right(
            ui,
            inner_left + left_w,
            title_cy,
            &cur_text,
            &pill_font,
            pal.primary,
            pal.on_primary,
            22.0,
            8.0,
            11.0,
        );
    }

    // Description row: the URL for URL profiles, a kind description otherwise.
    let desc_cy = card_top + CARD_PAD + TITLE_ROW + 6.0 + ROW * 0.5;
    let desc_font = FontId::proportional(12.5);
    let desc_text = match profile.kind {
        ProfileType::Url => {
            let url = profile.url.trim();
            if url.is_empty() {
                tr(lang, "未设置订阅链接", "No subscription URL").to_string()
            } else {
                format!("{} {}", ic::LINK, url)
            }
        }
        other => format!("{} {}", fmt::type_icon(other), fmt::kind_description(other, lang)),
    };
    let desc = fmt::ellipsize(ui, &desc_text, &desc_font, text_w);
    fmt::paint_left(
        ui,
        egui::pos2(text_x, desc_cy),
        &desc,
        &desc_font,
        pal.on_surface_variant,
    );

    // Meta row: last update + optional auto-update interval.
    let meta_cy = desc_cy + 10.0 + 2.0 + ROW * 0.5;
    let meta_font = FontId::proportional(12.0);
    let mut meta = format!(
        "{} {}",
        ic::CLOCK,
        fmt::format_updated(profile.last_update, now_secs, lang)
    );
    if profile.auto_update {
        meta.push_str(&format!(
            "   {} {}",
            ic::ARROWS_CLOCKWISE,
            fmt::format_auto_update(profile.auto_update_interval_ms, lang)
        ));
    }
    let meta = fmt::ellipsize(ui, &meta, &meta_font, text_w);
    fmt::paint_left(
        ui,
        egui::pos2(text_x, meta_cy),
        &meta,
        &meta_font,
        pal.on_surface_variant,
    );

    // Subscription inset block (traffic quota + expiry) on the right column.
    if let Some(info) = sub {
        if sub_w > 0.0 {
            let sub_h = fmt::subscription_height(info);
            let sub_rect = Rect::from_min_size(
                egui::pos2(inner_right - sub_w, card_top + (card_h - sub_h) * 0.5),
                egui::vec2(sub_w, sub_h),
            );
            paint_subscription(ui, pal, lang, now_secs, info, sub_rect);
        }
    }

    // Action row: regular widgets in a right-to-left child region at the bottom
    // of the left column. Order added -> rightmost first.
    let actions_rect = Rect::from_min_size(
        egui::pos2(text_x, card_top + ACTIONS_TOP),
        egui::vec2(text_w, ACTIONS_H),
    );
    ui.scope_builder(
        UiBuilder::new()
            .max_rect(actions_rect)
            .layout(Layout::right_to_left(Align::Center)),
        |ui| {
            ui.set_clip_rect(ui.clip_rect().intersect(rect));
            if current {
                ui.label(
                    RichText::new(format!("{} {}", ic::CHECK, tr(lang, "当前使用中", "In use")))
                        .size(12.0)
                        .color(pal.success),
                );
            } else if components::outlined_button(ui, tr(lang, "应用", "Apply"), Some(ic::PLAY))
                .clicked()
            {
                actions.apply = true;
            }
            if matches!(profile.kind, ProfileType::Url)
                && components::tonal_button(
                    ui,
                    tr(lang, "更新", "Update"),
                    Some(ic::ARROWS_CLOCKWISE),
                )
                .clicked()
            {
                actions.refresh = true;
            }
            if components::text_button(ui, tr(lang, "编辑", "Edit"), Some(ic::PENCIL_SIMPLE))
                .clicked()
            {
                actions.edit = true;
            }
            if components::text_button(ui, tr(lang, "删除", "Delete"), Some(ic::TRASH)).clicked() {
                actions.delete = true;
            }
        },
    );

    // Clicking anywhere else on the card applies it. Action buttons take
    // precedence: a click that hit a button never falls through to the card.
    if clicked && !current && !actions.any() {
        actions.apply = true;
    }
    actions
}

// ---------------------------------------------------------------------------
// Subscription block
// ---------------------------------------------------------------------------

fn traffic_color(pal: &Palette, tone: fmt::TrafficTone) -> Color32 {
    match tone {
        fmt::TrafficTone::Normal => pal.primary,
        fmt::TrafficTone::Warning => pal.warning,
        fmt::TrafficTone::Danger => pal.error,
    }
}

/// `(foreground, pill fill)` for an expiry state.
fn expiry_colors(pal: &Palette, tone: fmt::ExpiryTone) -> (Color32, Color32) {
    match tone {
        fmt::ExpiryTone::Healthy => (pal.success, fmt::mix(pal.inset, pal.success, 0.16)),
        fmt::ExpiryTone::Never => (pal.on_surface_variant, pal.inset),
        fmt::ExpiryTone::Soon => (pal.warning, fmt::mix(pal.inset, pal.warning, 0.18)),
        fmt::ExpiryTone::Expired => (pal.error, fmt::mix(pal.inset, pal.error, 0.18)),
    }
}

fn paint_subscription(
    ui: &Ui,
    pal: &Palette,
    lang: Lang,
    now_secs: i64,
    info: &SubscriptionInfo,
    rect: Rect,
) {
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 12.0, pal.inset);

    let pad = 12.0;
    let x = rect.left() + pad;
    let right = rect.right() - pad;
    let w = (right - x).max(40.0);

    let label_font = FontId::proportional(11.5);
    let value_font = FontId::proportional(11.5);
    let ratio = fmt::traffic_ratio(info);
    let used = fmt::traffic_used(info);

    // Row 1: used / total traffic, percent (or "unlimited") on the right.
    let row1_cy = rect.top() + 10.0 + 8.0;
    let (right_text, right_col) = match ratio {
        Some(r) => (
            fmt::traffic_percent_text(r),
            traffic_color(pal, fmt::traffic_tone(r)),
        ),
        None => (
            tr(lang, "不限流量", "Unlimited").to_string(),
            pal.on_surface_variant,
        ),
    };
    let label = tr(lang, "流量", "Traffic");
    let lw = fmt::paint_left(ui, egui::pos2(x, row1_cy), label, &label_font, pal.on_surface_variant);
    let rw = fmt::paint_right(ui, right, row1_cy, &right_text, &label_font, right_col);
    let value_text = match ratio {
        Some(_) => format!("{} / {}", fmt::bytes(used), fmt::bytes(info.total)),
        None => fmt::bytes(used),
    };
    let value_text = fmt::ellipsize(
        ui,
        &value_text,
        &value_font,
        (w - lw - 6.0 - rw - 8.0).max(24.0),
    );
    fmt::paint_left(
        ui,
        egui::pos2(x + lw + 6.0, row1_cy),
        &value_text,
        &value_font,
        pal.on_surface,
    );

    // Quota bar.
    if let Some(r) = ratio {
        let bar = Rect::from_min_size(egui::pos2(x, rect.top() + 34.0), egui::vec2(w, 5.0));
        painter.rect_filled(bar, 2.5, fmt::mix(pal.inset, pal.on_surface, 0.14));
        let fill_w = if r > 0.0 {
            (w * r).max(6.0).min(w)
        } else {
            0.0
        };
        if fill_w > 0.0 {
            let fill = Rect::from_min_size(bar.min, egui::vec2(fill_w, 5.0));
            painter.rect_filled(fill, 2.5, traffic_color(pal, fmt::traffic_tone(r)));
        }
    }

    // Expiry row: date label on the left, remaining-time pill on the right.
    let exp_cy = if ratio.is_some() {
        rect.top() + 48.0 + 8.0
    } else {
        rect.top() + 34.0 + 8.0
    };
    let expiry = fmt::expiry_info(info, now_secs, lang);
    let (fg, pill_fill) = expiry_colors(pal, expiry.tone);
    let pill_font = FontId::proportional(10.5);
    let pill_w = expiry
        .remaining
        .as_ref()
        .map(|r| fmt::pill_width(ui, r, &pill_font, 7.0))
        .unwrap_or(0.0);
    if let Some(rem) = &expiry.remaining {
        fmt::paint_pill_right(ui, right, exp_cy, rem, &pill_font, pill_fill, fg, 18.0, 7.0, 9.0);
    }
    let date_text = format!("{} {}", ic::CALENDAR_BLANK, expiry.text);
    let text_font = FontId::proportional(11.5);
    let text_avail = w - if expiry.remaining.is_some() { pill_w + 8.0 } else { 0.0 };
    let date_text = fmt::ellipsize(ui, &date_text, &text_font, text_avail.max(24.0));
    let text_col = match expiry.tone {
        fmt::ExpiryTone::Soon => pal.warning,
        fmt::ExpiryTone::Expired => pal.error,
        _ => pal.on_surface_variant,
    };
    fmt::paint_left(ui, egui::pos2(x, exp_cy), &date_text, &text_font, text_col);
}

// ---------------------------------------------------------------------------
// Empty state
// ---------------------------------------------------------------------------

fn empty_state(
    ui: &mut Ui,
    pal: &Palette,
    lang: Lang,
    dark: bool,
    add_click: &mut Option<AddTab>,
) {
    let w = ui.available_width().max(360.0);
    let wide = w >= 620.0;
    let content_h: f32 = if wide { 300.0 } else { 214.0 + 3.0 * 84.0 + 2.0 * 10.0 };
    let h = ui
        .available_height()
        .clamp((content_h + 64.0).max(380.0), 560.0);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(w, h), Sense::hover());
    // Keep the medallion, copy and quick-add tiles as one vertically centred
    // group when the panel is taller than its content.
    let top_off = ((h - content_h) * 0.5).max(0.0);
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, CARD_RADIUS, pal.card);
    painter.rect_stroke(
        rect,
        CARD_RADIUS,
        egui::Stroke::new(1.0, fmt::mix(pal.card, pal.outline_variant, 0.9)),
        egui::StrokeKind::Inside,
    );

    let center_x = rect.center().x;
    // Soft icon medallion.
    let icon_c = egui::pos2(center_x, rect.top() + top_off + 72.0);
    painter.circle_filled(
        icon_c,
        38.0,
        fmt::mix(pal.card, pal.primary, if dark { 0.18 } else { 0.12 }),
    );
    painter.text(
        icon_c,
        Align2::CENTER_CENTER,
        ic::STACK,
        FontId::proportional(32.0),
        pal.primary,
    );

    // Text block via a centered child ui so the title can be bold.
    let title_rect = Rect::from_min_max(
        egui::pos2(rect.left() + 24.0, rect.top() + top_off + 122.0),
        egui::pos2(rect.right() - 24.0, rect.top() + top_off + 180.0),
    );
    let mut child = ui.new_child(
        UiBuilder::new()
            .max_rect(title_rect)
            .layout(Layout::top_down(Align::Center)),
    );
    child.label(
        RichText::new(tr(lang, "还没有配置文件", "No profiles yet"))
            .size(18.0)
            .strong()
            .color(pal.on_surface),
    );
    child.add_space(5.0);
    child.label(
        RichText::new(tr(
            lang,
            "从订阅链接、本地文件或自定义 YAML 添加你的第一个配置",
            "Add your first profile from a subscription link, a local file, or custom YAML",
        ))
        .size(12.5)
        .color(pal.on_surface_variant),
    );

    // Three quick-add tiles.
    let tiles = [
        (
            AddTab::Url,
            ic::LINK,
            tr(lang, "从 URL 添加", "Add from URL"),
            tr(lang, "订阅链接或节点链接", "Subscription or node link"),
        ),
        (
            AddTab::File,
            ic::FILE,
            tr(lang, "从文件添加", "Add from file"),
            tr(lang, "导入本地 YAML 文件", "Import a local YAML file"),
        ),
        (
            AddTab::Custom,
            ic::CODE,
            tr(lang, "自定义", "Custom"),
            tr(lang, "手写 YAML 配置", "Write YAML by hand"),
        ),
    ];
    let tile_h = 84.0;
    let tile_gap = 12.0;
    let y0 = rect.top() + top_off + 214.0;
    if wide {
        let total_w = (w - 120.0).clamp(420.0, 720.0);
        let tile_w = (total_w - 2.0 * tile_gap) / 3.0;
        let x0 = center_x - total_w * 0.5;
        for (i, (tab, icon, title, desc)) in tiles.into_iter().enumerate() {
            let tile = Rect::from_min_size(
                egui::pos2(x0 + i as f32 * (tile_w + tile_gap), y0),
                egui::vec2(tile_w, tile_h),
            );
            if empty_tile(ui, pal, dark, tile, icon, title, desc, tab) {
                *add_click = Some(tab);
            }
        }
    } else {
        let total_w = (w - 80.0).clamp(260.0, 420.0);
        let x0 = center_x - total_w * 0.5;
        for (i, (tab, icon, title, desc)) in tiles.into_iter().enumerate() {
            let tile = Rect::from_min_size(
                egui::pos2(x0, y0 + i as f32 * (tile_h + 10.0)),
                egui::vec2(total_w, tile_h),
            );
            if empty_tile(ui, pal, dark, tile, icon, title, desc, tab) {
                *add_click = Some(tab);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn empty_tile(
    ui: &mut Ui,
    pal: &Palette,
    dark: bool,
    tile: Rect,
    icon: &str,
    title: &str,
    desc: &str,
    tab: AddTab,
) -> bool {
    let id = egui::Id::unique(("profiles-empty-tile", tab as u8));
    let resp = ui.interact(tile, id, Sense::click());
    let hovered = resp.hovered();
    let clicked = resp.clicked();
    if hovered {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    let painter = ui.painter_at(tile);
    let fill = if hovered {
        fmt::mix(pal.block, pal.primary, if dark { 0.10 } else { 0.06 })
    } else {
        pal.block
    };
    painter.rect_filled(tile, 14.0, fill);
    let stroke = if hovered {
        egui::Stroke::new(1.0, fmt::mix(fill, pal.primary, 0.5))
    } else {
        egui::Stroke::new(1.0, pal.outline_variant)
    };
    painter.rect_stroke(tile, 14.0, stroke, egui::StrokeKind::Inside);

    let icon_rect = Rect::from_min_size(
        egui::pos2(tile.left() + 14.0, tile.top() + (tile.height() - 40.0) * 0.5),
        egui::vec2(40.0, 40.0),
    );
    painter.rect_filled(icon_rect, 11.0, fmt::mix(fill, pal.primary, 0.14));
    painter.text(
        icon_rect.center(),
        Align2::CENTER_CENTER,
        icon,
        FontId::proportional(19.0),
        pal.primary,
    );

    let tx = tile.left() + 66.0;
    let text_w = (tile.right() - 12.0 - tx).max(20.0);
    let title_font = FontId::proportional(13.5);
    let desc_font = FontId::proportional(11.5);
    let cy = tile.center().y;
    let title = fmt::ellipsize(ui, title, &title_font, text_w);
    fmt::paint_left(ui, egui::pos2(tx, cy - 8.0), &title, &title_font, pal.on_surface);
    let desc = fmt::ellipsize(ui, desc, &desc_font, text_w);
    fmt::paint_left(
        ui,
        egui::pos2(tx, cy + 10.0),
        &desc,
        &desc_font,
        pal.on_surface_variant,
    );
    clicked
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(kind: ProfileType, sub: Option<SubscriptionInfo>) -> Profile {
        Profile {
            id: 1,
            label: "x".to_string(),
            kind,
            subscription_info: sub,
            ..Profile::default()
        }
    }

    #[test]
    fn card_height_fits_the_left_column_and_subscription_block() {
        let plain = profile(ProfileType::Url, None);
        assert_eq!(card_height(&plain), CARD_H);
        assert!(ACTIONS_TOP + ACTIONS_H <= CARD_H, "actions must fit in the card");

        let unlimited = profile(
            ProfileType::Url,
            Some(SubscriptionInfo {
                upload: 0,
                download: 0,
                total: 0,
                expire: 0,
            }),
        );
        assert_eq!(card_height(&unlimited), CARD_H);

        let quota = profile(
            ProfileType::Url,
            Some(SubscriptionInfo {
                upload: 10,
                download: 40,
                total: 100,
                expire: 0,
            }),
        );
        assert_eq!(card_height(&quota), CARD_H);
        // Subscription block must fit inside the card body.
        assert!(fmt::subscription_height(quota.subscription_info.as_ref().unwrap()) <= CARD_H - 32.0);
        assert!(fmt::subscription_height(unlimited.subscription_info.as_ref().unwrap()) <= CARD_H - 32.0);
    }
}
