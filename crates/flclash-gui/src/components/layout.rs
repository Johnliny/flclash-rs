//! Layout primitives: cards, blocks, page headers, section titles, setting
//! rows, toggle rows and empty states.
//!
//! Rows are laid out on explicit rectangles instead of nested `horizontal`
//! containers so the left text column and the right control column keep the
//! same rhythm regardless of how the surrounding page arranges its widgets.

use std::sync::Arc;

use eframe::egui::{
    Align, Color32, CornerRadius, CursorIcon, FontId, Galley, InnerResponse, Key, Layout, Painter,
    Rect, RichText, Sense, Stroke, StrokeKind, Ui, UiBuilder, Vec2, pos2, text::LayoutJob,
    text::TextFormat, text::TextWrapping, vec2,
};

use crate::theme::{self, Palette};

use super::inputs;
use super::util;

const SETTING_GAP: f32 = 20.0;
const TOGGLE_W: f32 = 44.0;
const TOGGLE_H: f32 = 24.0;

// ---------------------------------------------------------------------------
// Cards
// ---------------------------------------------------------------------------

/// Raised card on the page surface. Always fills the available width so a
/// stack of cards shares the same left and right edge.
pub fn card(ui: &mut Ui, add: impl FnOnce(&mut Ui)) -> InnerResponse<()> {
    let p = theme::palette(ui.ctx());
    theme::frame_card(&p).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        add(ui);
    })
}

/// Secondary panel nested inside a card (group blocks, detail wells).
pub fn block(ui: &mut Ui, add: impl FnOnce(&mut Ui)) -> InnerResponse<()> {
    let p = theme::palette(ui.ctx());
    theme::frame_block(&p).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        add(ui);
    })
}

// ---------------------------------------------------------------------------
// Page header
// ---------------------------------------------------------------------------

/// Page title (24-26 semibold) with a muted subtitle and right-aligned
/// controls. The `right` closure runs in a right-to-left layout, so items
/// added first sit furthest right.
pub fn page_header(ui: &mut Ui, title: &str, subtitle: Option<&str>, right: impl FnOnce(&mut Ui)) {
    let p = theme::palette(ui.ctx());
    let full_w = ui.available_width();
    let controls_reserve = 330.0;
    let text_w = (full_w - controls_reserve).max(200.0);

    let title_font = theme::bold(25.0);
    let sub_font = theme::proportional(13.0);
    let painter = ui.painter();
    let title_g = painter.layout(title.to_owned(), title_font, p.on_surface, text_w);
    let sub_g = subtitle.map(|s| painter.layout(s.to_owned(), sub_font, p.on_surface_variant, text_w));
    let title_h = title_g.size().y;
    let sub_h = sub_g.as_ref().map(|g| g.size().y).unwrap_or(0.0);
    let gap = if subtitle.is_some() { 2.0 } else { 0.0 };
    let row_h = (title_h + gap + sub_h).max(40.0);

    ui.allocate_ui_with_layout(
        Vec2::new(full_w, row_h),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.allocate_ui_with_layout(
                Vec2::new(text_w, row_h),
                Layout::top_down(Align::Min),
                |ui| {
                    ui.spacing_mut().item_spacing.y = gap;
                    ui.label(RichText::new(title).font(theme::bold(25.0)).color(p.on_surface));
                    if let Some(sub) = subtitle {
                        ui.label(
                            RichText::new(sub)
                                .font(theme::proportional(13.0))
                                .color(p.on_surface_variant),
                        );
                    }
                },
            );
            ui.with_layout(Layout::right_to_left(Align::Center), right);
        },
    );
    // item_spacing adds another 10 pt before the page body.
    ui.add_space(6.0);
}

// ---------------------------------------------------------------------------
// Section title
// ---------------------------------------------------------------------------

/// Card-level section heading: a short accent bar followed by a semibold
/// label. Sized to its 24 pt row; the surrounding item spacing separates it
/// from the rows below.
pub fn section_title(ui: &mut Ui, title: &str) {
    let p = theme::palette(ui.ctx());
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, 24.0), Sense::hover());
    let painter = ui.painter();
    let bar_h = 14.0;
    let bar = Rect::from_min_size(
        pos2(rect.left(), rect.center().y - bar_h * 0.5),
        vec2(3.5, bar_h),
    );
    painter.rect_filled(bar, CornerRadius::same(2), p.primary);
    let galley = painter.layout_no_wrap(title.to_owned(), theme::bold(15.5), p.on_surface);
    painter.galley(
        pos2(rect.left() + 11.0, rect.center().y - galley.size().y * 0.5),
        galley,
        p.on_surface,
    );
}

// ---------------------------------------------------------------------------
// Setting row
// ---------------------------------------------------------------------------

/// Wrapped description galley for a row's left column.
fn row_texts(
    painter: &Painter,
    p: &Palette,
    title: &str,
    description: Option<&str>,
    text_w: f32,
) -> (Arc<Galley>, Option<Arc<Galley>>) {
    let title_g = painter.layout_no_wrap(title.to_owned(), theme::medium(14.0), p.on_surface);
    let desc_g = description
        .filter(|d| !d.is_empty())
        .map(|d| painter.layout(d.to_owned(), theme::proportional(12.5), p.on_surface_variant, text_w));
    (title_g, desc_g)
}

fn text_block_height(title_g: &Galley, desc_g: Option<&Galley>) -> f32 {
    match desc_g {
        Some(d) => title_g.size().y + 3.0 + d.size().y,
        None => title_g.size().y,
    }
}

fn paint_text_block(
    painter: &Painter,
    rect: Rect,
    title_g: &Arc<Galley>,
    desc_g: Option<&Arc<Galley>>,
    h: f32,
    p: &Palette,
) {
    let y0 = rect.center().y - h * 0.5;
    painter.galley(pos2(rect.left() + 2.0, y0), title_g.clone(), p.on_surface);
    if let Some(d) = desc_g {
        let y = y0 + title_g.size().y + 3.0;
        painter.galley(pos2(rect.left() + 2.0, y), d.clone(), p.on_surface_variant);
    }
}

/// Label row: title + optional description on the left, controls flush right.
///
/// The control closure runs in a right-to-left layout, so the first widget it
/// adds sits furthest right. Most controls are single widgets (segmented
/// control, dropdown, buttons) and right-align cleanly; rows that nest a
/// `ui.horizontal` (text field + suffix, swatch strip) should add their items
/// in reverse when `ui.layout().prefer_right_to_left()` is true.
pub fn setting_row(ui: &mut Ui, title: &str, description: Option<&str>, add_control: impl FnOnce(&mut Ui)) {
    let p = theme::palette(ui.ctx());
    let full_w = ui.available_width();
    let left_w = (full_w * 0.40).clamp(150.0, 340.0).min((full_w - 170.0).max(120.0));
    let desc_w = (left_w - 8.0).max(60.0);

    let (title_g, desc_g) = row_texts(ui.painter(), &p, title, description, desc_w);
    let text_h = text_block_height(&title_g, desc_g.as_deref());
    let row_h = (text_h + 14.0).max(48.0);

    let (rect, _) = ui.allocate_exact_size(Vec2::new(full_w, row_h), Sense::hover());
    // Paint the left column before the child UI so controls draw on top.
    {
        let painter = ui.painter();
        paint_text_block(painter, rect, &title_g, desc_g.as_ref(), text_h, &p);
    }

    let ctrl_rect = Rect::from_min_max(
        pos2(rect.left() + left_w + SETTING_GAP, rect.top() + 2.0),
        pos2(rect.right() - 2.0, rect.bottom() - 2.0),
    );
    let mut child = ui.new_child(
        UiBuilder::new()
            .max_rect(ctrl_rect)
            .layout(Layout::right_to_left(Align::Center)),
    );
    child.spacing_mut().item_spacing.x = 8.0;
    add_control(&mut child);
}

// ---------------------------------------------------------------------------
// Toggle row
// ---------------------------------------------------------------------------

/// Whole-row clickable toggle: title + description on the left, animated
/// switch flush right. Clicking anywhere on the row flips the value.
/// Returns `true` when the value changed this frame.
pub fn toggle_row(ui: &mut Ui, title: &str, description: Option<&str>, value: &mut bool) -> bool {
    let theme = theme::current(ui.ctx());
    let p = theme.palette.clone();
    let dark = theme.dark;
    let enabled = ui.is_enabled();
    let full_w = ui.available_width();
    let text_w = (full_w - TOGGLE_W - 34.0).max(80.0);
    let desc_w = text_w;

    let (title_g, desc_g) = row_texts(ui.painter(), &p, title, description, desc_w);
    let text_h = text_block_height(&title_g, desc_g.as_deref());
    let row_h = (text_h + 16.0).max(52.0);

    let (rect, mut row_resp) = ui.allocate_exact_size(Vec2::new(full_w, row_h), Sense::click());
    let hovered = enabled && ui.rect_contains_pointer(rect);
    let focused = enabled && row_resp.has_focus();
    let pressed = enabled && row_resp.is_pointer_button_down_on();

    // Hover wash extends slightly into the card padding so the whole row reads
    // as one pill without touching the card edge.
    let wash = rect.expand2(vec2(8.0, 0.0));
    let wash_radius = CornerRadius::same(10);
    if hovered || pressed {
        let a = if dark {
            if pressed { 24 } else { 14 }
        } else if pressed {
            20
        } else {
            9
        };
        ui.painter().rect_filled(wash, wash_radius, util::alpha(p.on_surface, a));
    }
    if focused {
        ui.painter().rect_stroke(
            wash,
            wash_radius,
            Stroke::new(1.5, util::alpha(p.focus, 190)),
            StrokeKind::Inside,
        );
    }
    paint_text_block(ui.painter(), rect, &title_g, desc_g.as_ref(), text_h, &p);

    // Switch, flush with the right edge.
    let sw_rect = Rect::from_min_size(
        pos2(rect.right() - TOGGLE_W, rect.center().y - TOGGLE_H * 0.5),
        vec2(TOGGLE_W, TOGGLE_H),
    );
    let mut child = ui.new_child(
        UiBuilder::new()
            .max_rect(sw_rect)
            .layout(Layout::left_to_right(Align::Center)),
    );
    let sw = inputs::switch(&mut child, value);

    let mut changed = sw.changed();
    if row_resp.clicked() && !sw.clicked() {
        *value = !*value;
        changed = true;
    }
    if row_resp.has_focus() && ui.input(|i| i.key_pressed(Key::Space)) {
        *value = !*value;
        changed = true;
    }
    if changed {
        row_resp.mark_changed();
    }
    if enabled {
        let _ = row_resp.on_hover_cursor(CursorIcon::PointingHand);
    }
    changed
}

// ---------------------------------------------------------------------------
// Empty state
// ---------------------------------------------------------------------------

/// Centred icon in a tonal circle with a title and a hint. Content-sized;
/// callers may add an action button below it.
pub fn empty_state(ui: &mut Ui, icon: &str, title: &str, hint: &str) {
    let theme = theme::current(ui.ctx());
    let p = theme.palette.clone();
    let dark = theme.dark;
    let w = ui.available_width();
    let hint_w = (w * 0.66).clamp(200.0, 460.0);

    let circle = 64.0;
    let pad_top = 20.0;
    let gap = 14.0;
    let gap2 = 5.0;
    let pad_bottom = 20.0;

    let painter = ui.painter();
    let title_g = painter.layout_no_wrap(title.to_owned(), theme::medium(15.5), p.on_surface);
    let hint_g = centered_galley(
        painter,
        hint,
        theme::proportional(12.5),
        p.on_surface_variant,
        hint_w,
    );
    let total_h = pad_top + circle + gap + title_g.size().y + gap2 + hint_g.size().y + pad_bottom;

    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, total_h), Sense::hover());
    let cx = rect.center().x;
    let painter = ui.painter();

    let c = pos2(cx, rect.top() + pad_top + circle * 0.5);
    let hi_alpha = if dark { 28 } else { 18 };
    let ring_alpha = if dark { 64 } else { 46 };
    let mut t = rect.top() + pad_top;

    // Soft tonal circle with a hairline ring so it reads on both card tones.
    painter.circle_filled(c, circle * 0.5, util::alpha(p.primary, hi_alpha));
    painter.circle_stroke(c, circle * 0.5, Stroke::new(1.0, util::alpha(p.primary, ring_alpha)));
    util::paint_icon_at(painter, c, icon, 30.0, p.primary, false, 0.0);

    t += circle + gap;
    painter.galley(pos2(cx - title_g.size().x * 0.5, t), title_g.clone(), p.on_surface);
    t += title_g.size().y + gap2;
    painter.galley(pos2(cx, t), hint_g, p.on_surface_variant);
}

/// Lay out a centred, wrapped block of text. The galley's origin is the
/// horizontal centre so it can be painted at `(center_x, top)`.
fn centered_galley(painter: &Painter, text: &str, font: FontId, color: Color32, max_w: f32) -> Arc<Galley> {
    let mut job = LayoutJob::default();
    job.halign = Align::Center;
    job.wrap = TextWrapping {
        max_width: max_w,
        ..Default::default()
    };
    job.append(
        text,
        0.0,
        TextFormat {
            font_id: font,
            color,
            ..Default::default()
        },
    );
    painter.layout_job(job)
}

// Re-exported so pages can build matching small indicators without reaching
// into egui's text layout types.
#[allow(dead_code)]
pub(crate) fn paint_wrapped_centered(
    painter: &Painter,
    center_x: f32,
    top: f32,
    text: &str,
    font: FontId,
    color: Color32,
    max_w: f32,
) -> f32 {
    let g = centered_galley(painter, text, font, color, max_w);
    let h = g.size().y;
    painter.galley(pos2(center_x, top), g, color);
    h
}
