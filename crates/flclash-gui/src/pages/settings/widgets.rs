//! Small local building blocks shared by the settings sections.
//!
//! Everything here is private to the settings page; shared widgets live in
//! `crate::components`. Keeping these local lets the settings page tune its
//! own density (section menu pills, preset swatches, inline notices) without
//! touching the shared component contract.

use eframe::egui::{
    self, Align2, Color32, CursorIcon, FontId, Response, RichText, Sense, Stroke, Ui, Vec2,
};
use egui_phosphor::regular as ph;
use flclash_core::model::AppSettings;

use crate::components;
use crate::theme::Palette;

use super::{Field, SectionCtx};

/// Vertical breathing room between two cards.
pub(crate) const CARD_GAP: f32 = 14.0;

/// Fade a colour's alpha without touching its RGB channels.
pub(crate) fn fade(color: Color32, alpha: f32) -> Color32 {
    let a = (alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), a)
}

/// Hairline separator between two setting rows. `setting_row` rows do not
/// draw their own divider, so sections opt in where a visual break helps.
pub(crate) fn hairline(ui: &mut Ui, p: &Palette) {
    ui.add_space(2.0);
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 1.0), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, p.divider);
    ui.add_space(2.0);
}

/// Round colour preset with a selection ring and a contrast-aware check mark.
/// Returns the click response; the caller persists `selected`.
pub(crate) fn swatch(ui: &mut Ui, p: &Palette, color: Color32, selected: bool) -> Response {
    let size = 38.0;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(size, size), Sense::click());
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    let center = rect.center();
    let painter = ui.painter();
    if selected {
        painter.circle_stroke(center, 17.0, Stroke::new(2.0, color));
    } else if resp.hovered() {
        painter.circle_stroke(center, 17.0, Stroke::new(1.5, fade(color, 0.5)));
    }
    if resp.has_focus() {
        painter.circle_stroke(center, 18.5, Stroke::new(1.5, p.primary));
    }
    painter.circle_filled(center, 14.0, color);
    if selected {
        let lum = 0.2126 * color.r() as f32 + 0.7152 * color.g() as f32 + 0.0722 * color.b() as f32;
        let check = if lum > 0.62 {
            Color32::from_rgb(24, 24, 28)
        } else {
            Color32::WHITE
        };
        painter.text(
            center,
            Align2::CENTER_CENTER,
            ph::CHECK,
            FontId::proportional(14.0),
            check,
        );
    }
    resp
}

/// Visual tone of an inline notice.
#[derive(Clone, Copy)]
pub(crate) enum Tone {
    Warning,
}

/// Full-width inline notice box (e.g. the TUN privileges warning).
pub(crate) fn notice(ui: &mut Ui, p: &Palette, tone: Tone, icon: &str, text: &str) {
    let (fill, fg, icon_color) = match tone {
        Tone::Warning => (
            p.warning_container,
            p.on_warning_container,
            p.on_warning_container,
        ),
    };
    egui::Frame::new()
        .fill(fill)
        .corner_radius(12.0)
        .inner_margin(egui::Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.label(RichText::new(icon).size(15.0).color(icon_color));
                ui.add(egui::Label::new(RichText::new(text).size(12.5).color(fg)).wrap());
            });
        });
}

/// Low-key informational line used for hints below cards and inside them.
pub(crate) fn footnote(ui: &mut Ui, p: &Palette, icon: &str, text: &str) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.label(RichText::new(icon).size(13.0).color(p.on_surface_variant));
        ui.add(egui::Label::new(RichText::new(text).size(12.0).color(p.on_surface_variant)).wrap());
    });
}

/// A toggle row with a short "saved" feedback path: mutates the settings field
/// and pushes `SettingsChanged { apply }` when the switch is flipped.
///
/// Dedicated shell actions (system proxy, autostart) are wired inline in the
/// sections instead, because they need `AppAction::SetSystemProxy` /
/// `SetAutostart` rather than a plain settings change.
pub(crate) fn toggle(
    ui: &mut Ui,
    sx: &mut SectionCtx,
    title: &str,
    description: &str,
    get: impl Fn(&AppSettings) -> bool,
    set: impl FnOnce(&mut AppSettings, bool),
    apply: bool,
) {
    let mut on = get(sx.settings);
    if components::toggle_row(ui, title, Some(description), &mut on) {
        set(sx.settings, on);
        sx.changed(apply);
    }
}

/// A setting row whose control is a buffered text field.
///
/// The buffer lives in `State` (never in `AppSettings`) so partially typed or
/// invalid input never reaches the persisted settings. The value is validated
/// and committed on blur / Enter; see `State::commit_field`.
pub(crate) fn text_row(
    ui: &mut Ui,
    sx: &mut SectionCtx,
    field: Field,
    title: &str,
    description: &str,
    hint: &str,
    suffix: Option<&str>,
    width: f32,
) {
    let p = sx.p;
    let id = field.id();
    let buf = sx.st.buffer_mut(field);
    let mut resp: Option<Response> = None;
    components::setting_row(ui, title, Some(description), |ui| {
        // 控件区是 RTL 布局，`ui.horizontal` 会把子项从右往左排；RTL 下先放后缀，
        // 视觉上仍是「输入框 + 单位后缀」，与 LTR 保持一致。
        let rtl = ui.layout().prefer_right_to_left();
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let suffix_ui = |ui: &mut Ui| {
                if let Some(suffix) = suffix {
                    ui.label(RichText::new(suffix).size(12.5).color(p.on_surface_variant));
                }
            };
            if rtl {
                suffix_ui(ui);
                resp = Some(components::text_input(ui, id, buf, hint, width));
            } else {
                resp = Some(components::text_input(ui, id, buf, hint, width));
                suffix_ui(ui);
            }
        });
    });
    let Some(resp) = resp else { return };
    if resp.has_focus() {
        sx.st.focus = Some(field);
    }
    let enter = resp.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
    if resp.lost_focus() || enter {
        sx.commit(field);
    }
}

/// Section helper: a segmented control bound to `AppSettings`; pushes
/// `SettingsChanged { apply }` only when the selection actually changed.
pub(crate) fn segmented_field<T: PartialEq + Copy>(
    ui: &mut Ui,
    sx: &mut SectionCtx,
    id: &str,
    options: &[(T, &str)],
    current: T,
    set: impl FnOnce(&mut AppSettings, T),
    apply: bool,
) {
    if let Some(next) = components::segmented(ui, id, options, current) {
        if next != current {
            set(sx.settings, next);
            sx.changed(apply);
        }
    }
}
