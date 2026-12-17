//! Overlays: modal dialogs, confirm dialogs and the toast stack.
//!
//! Modals use `egui::Modal` (a centred foreground area with a scrim), but the
//! card itself is a solid floating surface with a hairline outline and a soft
//! shadow so content never floats unreadably over the page.

use std::fmt::Debug;
use std::hash::Hash;

use eframe::egui::{
    Align, Align2, Area, Color32, Context, CornerRadius, Frame, Id, Layout, Margin, Order, RichText,
    Shadow, Stroke, Ui, vec2,
};
use egui_phosphor::regular as ph;
use flclash_core::model::NoticeLevel;

use crate::theme::{self, Palette};

use super::buttons::{danger_button, icon_button, primary_button, text_button};
use super::util;
use super::{ModalState, ToastItem};

/// How long a toast stays on screen (seconds).
pub const TOAST_LIFETIME: f64 = 3.5;

fn dialog_frame(p: &Palette) -> Frame {
    Frame::new()
        .fill(p.floating)
        .corner_radius(20.0)
        .inner_margin(Margin::same(22))
        .stroke(Stroke::new(1.0, p.outline_variant))
        .shadow(Shadow {
            offset: [0, 16],
            blur: 48,
            spread: 4,
            color: p.shadow,
        })
}

/// A modal card centred over a dimmed scrim. `id` must be stable across
/// frames while the dialog is open. The returned state reports whether the
/// user asked to dismiss it (close button, `Esc` or a click on the scrim).
pub fn modal(
    ctx: &Context,
    id: impl Hash + Debug,
    title: &str,
    width: f32,
    add: impl FnOnce(&mut Ui),
) -> ModalState {
    let theme = theme::current(ctx);
    let p = theme.palette.clone();
    let zh = util::has_cjk(title);
    let mut close_clicked = false;
    let modal_id = Id::unique(("flclash-modal", format!("{id:?}")));
    let inner_w = (width - 44.0).max(220.0);
    let frame = dialog_frame(&p);

    let resp = egui::Modal::new(modal_id)
        .backdrop_color(p.scrim)
        .frame(frame)
        .show(ctx, |ui| {
            ui.set_width(inner_w);
            ui.spacing_mut().item_spacing = vec2(8.0, 10.0);
            // Header: title left, close button right.
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(RichText::new(title).font(theme::bold(18.0)).color(p.on_surface));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let tip = if zh { "关闭" } else { "Close" };
                    if icon_button(ui, ph::X, tip).clicked() {
                        close_clicked = true;
                    }
                });
            });
            ui.add_space(2.0);
            add(ui);
        });

    let should_close = close_clicked || resp.should_close();
    ModalState {
        open: true,
        close_requested: should_close,
    }
}

/// Confirmation dialog. Sets `*open = false` when confirmed, cancelled or
/// dismissed; returns `true` only when the confirm action was chosen.
pub fn confirm_dialog(
    ctx: &Context,
    id: impl Hash + Debug,
    open: &mut bool,
    title: &str,
    message: &str,
    confirm_text: &str,
    danger: bool,
) -> bool {
    if !*open {
        return false;
    }
    let theme = theme::current(ctx);
    let p = theme.palette.clone();
    let dark = theme.dark;
    let zh = util::has_cjk(title) || util::has_cjk(message) || util::has_cjk(confirm_text);
    let cancel_text = if zh { "取消" } else { "Cancel" };
    let mut confirmed = false;
    let mut cancelled = false;
    let modal_id = Id::unique(("flclash-confirm", format!("{id:?}")));
    let inner_w = 428.0 - 44.0;

    let (icon, tone, wash) = if danger {
        (
            ph::WARNING,
            p.error,
            util::alpha(p.error, if dark { 51 } else { 34 }),
        )
    } else {
        (
            ph::QUESTION,
            p.primary,
            util::alpha(p.primary, if dark { 51 } else { 34 }),
        )
    };

    let frame = dialog_frame(&p);
    let resp = egui::Modal::new(modal_id)
        .backdrop_color(p.scrim)
        .frame(frame)
        .show(ctx, |ui| {
            ui.set_width(inner_w);
            ui.spacing_mut().item_spacing = vec2(8.0, 10.0);

            // Header: tone icon in a soft circle + title.
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                let (rect, _) = ui.allocate_exact_size(vec2(40.0, 40.0), egui::Sense::hover());
                let c = rect.center();
                ui.painter().circle_filled(c, 20.0, wash);
                util::paint_icon_at(ui.painter(), c, icon, 20.0, tone, false, 0.0);
                ui.label(RichText::new(title).font(theme::bold(18.0)).color(p.on_surface));
            });
            ui.add_space(2.0);
            ui.add(
                egui::Label::new(
                    RichText::new(message)
                        .font(theme::proportional(13.5))
                        .color(p.on_surface_variant),
                )
                .wrap(),
            );
            ui.add_space(8.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let go = if danger {
                    danger_button(ui, confirm_text, None)
                } else {
                    primary_button(ui, confirm_text, None)
                };
                if go.clicked() {
                    confirmed = true;
                }
                if text_button(ui, cancel_text, None).clicked() {
                    cancelled = true;
                }
            });
        });

    let dismissed = resp.should_close();
    if confirmed || cancelled || dismissed {
        *open = false;
    }
    confirmed
}

// ---------------------------------------------------------------------------
// Toasts
// ---------------------------------------------------------------------------

fn level_visual(level: NoticeLevel, p: &Palette) -> (&'static str, Color32) {
    match level {
        NoticeLevel::Info => (ph::INFO, p.primary),
        NoticeLevel::Success => (ph::CHECK_CIRCLE, p.success),
        NoticeLevel::Warning => (ph::WARNING, p.warning),
        NoticeLevel::Error => (ph::X_CIRCLE, p.error),
    }
}

/// Bottom-right stack of floating toast cards. Entries older than
/// [`TOAST_LIFETIME`] are dropped; callers push new items with
/// `created = ctx.input(|i| i.time)`.
pub fn toast_stack(ctx: &Context, toasts: &mut Vec<ToastItem>) {
    let now = ctx.input(|i| i.time);
    toasts.retain(|t| now - t.created < TOAST_LIFETIME);
    if toasts.is_empty() {
        return;
    }
    ctx.request_repaint_after(std::time::Duration::from_millis(80));

    let p = theme::palette(ctx);
    let dark = theme::current(ctx).dark;

    Area::new(Id::unique("flclash-toasts"))
        .anchor(Align2::RIGHT_BOTTOM, [-24.0, -24.0])
        .order(Order::Foreground)
        .interactable(false)
        .show(ctx, |ui| {
            ui.spacing_mut().item_spacing = vec2(0.0, 8.0);
            for t in toasts.iter() {
                toast_card(ui, &p, dark, t, now);
            }
        });
}

fn toast_card(
    ui: &mut Ui,
    p: &Palette,
    dark: bool,
    t: &ToastItem,
    now: f64,
) {
    let age = (now - t.created).max(0.0) as f32;
    let fade = (age / 0.16).clamp(0.0, 1.0) * ((TOAST_LIFETIME as f32 - age) / 0.32).clamp(0.0, 1.0);
    let a = |c: Color32| -> Color32 {
        if fade >= 0.999 {
            c
        } else {
            util::alpha(c, (c.a() as f32 * fade).round() as u8)
        }
    };

    let (icon, tone) = level_visual(t.level, p);
    let text_w = 300.0;
    let mut job = egui::text::LayoutJob::default();
    job.wrap = egui::text::TextWrapping {
        max_width: text_w,
        ..Default::default()
    };
    job.append(
        &t.text,
        0.0,
        egui::text::TextFormat {
            font_id: theme::medium(13.0),
            color: a(p.on_surface),
            ..Default::default()
        },
    );
    let galley = ui.painter().layout_job(job);
    let icon_box = 20.0;
    let gap = 10.0;
    let pad_x = 14.0;
    let pad_y = 11.0;
    let w = (pad_x * 2.0 + icon_box + gap + galley.size().x).ceil().min(360.0);
    let h = (galley.size().y + pad_y * 2.0).max(44.0);

    // Slight upward slide as the toast fades in.
    let slide = (1.0 - (age / 0.18).clamp(0.0, 1.0)) * 10.0;
    let (rect, _) = ui.allocate_exact_size(vec2(w, h), egui::Sense::hover());
    let rect = rect.translate(vec2(0.0, slide));
    let painter = ui.painter();

    let radius: u8 = 12;
    // Shadow + solid card.
    let shadow = Shadow {
        offset: [0, 8],
        blur: 24,
        spread: 2,
        color: util::alpha(p.shadow, (p.shadow.a() as f32 * fade).round() as u8),
    };
    let fill = a(if dark { p.floating } else { p.card });
    let stroke = Stroke::new(1.0, a(p.outline_variant));
    painter.add(shadow.as_shape(rect, CornerRadius::same(radius)));
    painter.rect_filled(rect, radius, fill);
    painter.rect_stroke(rect, radius, stroke, egui::StrokeKind::Inside);

    // Level icon in a soft tone circle.
    let ic = egui::pos2(rect.left() + pad_x + icon_box * 0.5, rect.center().y);
    painter.circle_filled(ic, 13.0, a(util::alpha(tone, if dark { 46 } else { 32 })));
    util::paint_icon_at(painter, ic, icon, 16.0, a(tone), false, 0.0);

    // Message.
    painter.galley(
        egui::pos2(
            rect.left() + pad_x + icon_box + gap,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        p.on_surface,
    );
}
