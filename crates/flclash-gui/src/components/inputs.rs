//! Inputs: text fields, search fields, segmented controls, switches, dropdowns
//! and filter chips.

use std::fmt::Debug;
use std::hash::Hash;

use eframe::egui::{
    self, Align2, Color32, CornerRadius, CursorIcon, Direction, Frame, Id, Key, Layout, Margin,
    Response, RichText, Sense, Stroke, StrokeKind, Ui, UiBuilder, Vec2,
};
use egui_phosphor::regular as ph;

use crate::theme;

use super::util;

const FIELD_HEIGHT: f32 = 38.0;
const FIELD_RADIUS: f32 = 10.0;

// ---------------------------------------------------------------------------
// Text / search fields
// ---------------------------------------------------------------------------

fn input_impl(
    ui: &mut Ui,
    base_id: Id,
    value: &mut String,
    hint: &str,
    width: f32,
    leading: Option<&str>,
    clear: bool,
) -> Response {
    let p = theme::palette(ui.ctx());
    let ctx = ui.ctx().clone();
    let w = width.max(96.0);
    let radius = CornerRadius::same(FIELD_RADIUS as u8);
    let (rect, wrapper) = ui.allocate_exact_size(Vec2::new(w, FIELD_HEIGHT), Sense::click());

    let te_id = base_id.with("te");
    let focused = ctx.memory(|m| m.has_focus(te_id));
    let hovered = ui.rect_contains_pointer(rect);

    let leading_w = if leading.is_some() { 36.0 } else { 12.0 };
    let show_clear = clear && !value.is_empty();
    let trailing_w = if show_clear { 34.0 } else { 12.0 };

    let inner = egui::Rect::from_min_max(
        egui::pos2(rect.left() + leading_w, rect.top()),
        egui::pos2(rect.right() - trailing_w, rect.bottom()),
    );

    // Background first, then the embedded TextEdit, then the border on top so
    // the focus ring is never covered by the child widget.
    let painter = ui.painter().clone();
    painter.rect_filled(rect, radius, p.inset);

    let text_edit = egui::TextEdit::singleline(value)
        .id(te_id)
        .frame(Frame::new())
        .margin(Margin::symmetric(0, 0))
        .font(theme::proportional(14.0))
        .text_color(p.on_surface)
        .hint_text(RichText::new(hint).color(p.on_surface_variant))
        .desired_width(inner.width())
        .align(Align2::LEFT_CENTER)
        .clip_text(true);
    // `ui.put` would advance the parent layout cursor past `inner` (which is
    // inset from the allocated rect by the trailing padding), causing the next
    // widget in a horizontal row to land inside this field. Build a child Ui
    // that does not move the parent cursor instead.
    let mut child = ui.new_child(
        UiBuilder::new()
            .max_rect(inner)
            .layout(Layout::centered_and_justified(Direction::TopDown)),
    );
    let mut resp = child.add(text_edit);

    if wrapper.clicked() && !focused {
        resp.request_focus();
    }

    let (stroke, glow) = if focused {
        (Stroke::new(1.5, p.primary), Some(Stroke::new(3.0, util::alpha(p.primary, 34))))
    } else if hovered {
        (Stroke::new(1.0, util::mix(p.outline_variant, p.outline, 0.7)), None)
    } else {
        (Stroke::new(1.0, p.outline_variant), None)
    };
    if let Some(glow) = glow {
        painter.rect_stroke(rect.expand(1.5), CornerRadius::same((FIELD_RADIUS + 1.5) as u8), glow, StrokeKind::Middle);
    }
    painter.rect_stroke(rect, radius, stroke, StrokeKind::Inside);

    if let Some(icon) = leading {
        let icon_rect = egui::Rect::from_center_size(
            egui::pos2(rect.left() + 20.0, rect.center().y),
            Vec2::splat(18.0),
        );
        let color = if focused { p.primary } else { p.on_surface_variant };
        util::paint_icon(&painter, icon_rect, icon, 16.0, color, false);
    }

    if show_clear {
        let clear_rect = egui::Rect::from_center_size(
            egui::pos2(rect.right() - 17.0, rect.center().y),
            Vec2::splat(24.0),
        );
        let clear_resp = ui.interact(clear_rect, base_id.with("clear"), Sense::click());
        let clear_hover = clear_resp.hovered();
        if clear_hover {
            painter.circle_filled(clear_rect.center(), 11.0, util::alpha(p.on_surface, 16));
        }
        let color = if clear_hover { p.on_surface } else { p.on_surface_variant };
        util::paint_icon(&painter, clear_rect, ph::X_CIRCLE, 16.0, color, false);
        if clear_resp.clicked() {
            value.clear();
            resp.request_focus();
            resp.mark_changed();
        }
    }

    resp
}

/// Framed single-line text field with a focus ring. `width` is the outer width.
pub fn text_input(ui: &mut Ui, id: impl Hash + Debug, value: &mut String, hint: &str, width: f32) -> Response {
    input_impl(ui, Id::unique(id), value, hint, width, None, false)
}

/// Like [`text_input`] with a leading search glyph and an inline clear button.
pub fn search_input(ui: &mut Ui, id: impl Hash + Debug, value: &mut String, hint: &str, width: f32) -> Response {
    input_impl(ui, Id::unique(id), value, hint, width, Some(ph::MAGNIFYING_GLASS), true)
}

// ---------------------------------------------------------------------------
// Segmented control
// ---------------------------------------------------------------------------

const SEG_HEIGHT: f32 = 36.0;
const SEG_PAD: f32 = 3.0;
const SEG_OPT_H: f32 = SEG_HEIGHT - SEG_PAD * 2.0;
const SEG_OPT_PAD: f32 = 14.0;
const SEG_FONT: f32 = 13.5;

/// Pill-style segmented control. Returns `Some(value)` when the user picks a
/// different option this frame.
pub fn segmented<T: PartialEq + Copy>(
    ui: &mut Ui,
    id: impl Hash + Debug,
    options: &[(T, &str)],
    selected: T,
) -> Option<T> {
    let p = theme::palette(ui.ctx());
    let enabled = ui.is_enabled();
    let base = Id::unique(id);
    let painter = ui.painter().clone();
    let font = theme::medium(SEG_FONT);

    let galleys: Vec<_> = options
        .iter()
        .map(|(_, label)| painter.layout_no_wrap((*label).to_owned(), font.clone(), Color32::PLACEHOLDER))
        .collect();
    let widths: Vec<f32> = galleys
        .iter()
        .map(|g| (g.size().x + SEG_OPT_PAD * 2.0).max(46.0))
        .collect();
    let total_w: f32 = widths.iter().sum::<f32>() + SEG_PAD * 2.0;

    let (track, _track_resp) = ui.allocate_exact_size(Vec2::new(total_w, SEG_HEIGHT), Sense::hover());
    let track_radius = CornerRadius::same((SEG_HEIGHT * 0.5) as u8);
    painter.rect_filled(track, track_radius, p.inset);
    painter.rect_stroke(
        track,
        track_radius,
        Stroke::new(1.0, util::alpha(p.outline_variant, 220)),
        StrokeKind::Inside,
    );

    let mut out = None;
    let mut x = track.left() + SEG_PAD;
    for (i, (value, _)) in options.iter().enumerate() {
        let opt_rect = egui::Rect::from_min_size(
            egui::pos2(x, track.top() + SEG_PAD),
            Vec2::new(widths[i], SEG_OPT_H),
        );
        x += widths[i];
        let opt_resp = ui.interact(opt_rect, base.with(("seg", i)), Sense::click());
        let is_selected = *value == selected;
        let hovered = enabled && opt_resp.hovered();
        let pressed = enabled && opt_resp.is_pointer_button_down_on();
        let focused = enabled && opt_resp.has_focus();
        let r = CornerRadius::same((SEG_OPT_H * 0.5) as u8);

        if is_selected {
            painter.rect_filled(opt_rect, r, p.primary);
        } else if pressed {
            painter.rect_filled(opt_rect, r, util::alpha(p.on_surface, 26));
        } else if hovered {
            painter.rect_filled(opt_rect, r, util::alpha(p.on_surface, 16));
        }
        if focused {
            util::focus_ring(&painter, opt_rect, SEG_OPT_H * 0.5, util::alpha(p.focus, 190));
        }
        let color = if !enabled {
            util::alpha(p.on_surface, 96)
        } else if is_selected {
            p.on_primary
        } else if hovered {
            p.on_surface
        } else {
            p.on_surface_variant
        };
        let g = &galleys[i];
        let pos = egui::pos2(
            opt_rect.center().x - g.size().x * 0.5,
            opt_rect.center().y - g.size().y * 0.5,
        );
        painter.galley(pos, g.clone(), color);

        if enabled && opt_resp.clicked() && !is_selected {
            out = Some(*value);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Switch
// ---------------------------------------------------------------------------

/// Animated toggle switch (44×24).
pub fn switch(ui: &mut Ui, value: &mut bool) -> Response {
    let p = theme::palette(ui.ctx());
    let enabled = ui.is_enabled();
    let (rect, mut resp) = ui.allocate_exact_size(Vec2::new(44.0, 24.0), Sense::click());
    let painter = ui.painter().clone();

    let anim = ui.ctx().animate_bool_with_time(resp.id.with("knob"), *value, 0.14);
    let hovered = enabled && resp.hovered();
    let pressed = enabled && resp.is_pointer_button_down_on();
    let focused = enabled && resp.has_focus();

    if enabled && (resp.clicked() || (focused && ui.input(|i| i.key_pressed(Key::Space)))) {
        *value = !*value;
        resp.mark_changed();
    }
    let anim = if enabled { anim } else { anim.min(0.55) };

    let radius = CornerRadius::same(12);
    let track_off = util::mix(
        p.surface_variant,
        p.on_surface,
        if !enabled { 0.0 } else if pressed { 0.10 } else if hovered { 0.06 } else { 0.0 },
    );
    let track_on = if !enabled {
        util::alpha(p.on_surface, 60)
    } else if pressed {
        util::mix(p.primary, p.on_primary, 0.18)
    } else if hovered {
        util::mix(p.primary, p.on_primary, 0.10)
    } else {
        p.primary
    };
    let track = util::mix(track_off, track_on, anim);
    painter.rect_filled(rect, radius, track);
    if anim < 0.5 {
        painter.rect_stroke(rect, radius, Stroke::new(1.0, p.outline_variant), StrokeKind::Inside);
    }
    if focused {
        util::focus_ring(&painter, rect, 12.0, util::alpha(p.focus, 190));
    }

    let knob_r = 9.0;
    let knob_off = if enabled { p.outline } else { util::alpha(p.on_surface, 90) };
    let knob_on = if enabled { p.on_primary } else { util::alpha(p.on_surface, 190) };
    let knob_color = util::mix(knob_off, knob_on, anim);
    let knob_x = egui::lerp(
        (rect.left() + 3.0 + knob_r)..=(rect.right() - 3.0 - knob_r),
        anim,
    );
    // A faint halo on hover makes the knob feel alive without a shadow.
    if enabled && hovered {
        painter.circle_filled(
            egui::pos2(knob_x, rect.center().y),
            knob_r + 2.5,
            util::alpha(knob_color, 40),
        );
    }
    painter.circle_filled(egui::pos2(knob_x, rect.center().y), knob_r, knob_color);

    if enabled {
        resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    }
    resp
}

// ---------------------------------------------------------------------------
// Dropdown
// ---------------------------------------------------------------------------

/// Framed dropdown: a custom trigger plus a styled popup menu. Returns the
/// newly chosen value when it changes this frame.
pub fn dropdown<T: PartialEq + Clone>(
    ui: &mut Ui,
    id: impl Hash + Debug,
    selected: &T,
    options: &[(T, String)],
    width: f32,
) -> Option<T> {
    let p = theme::palette(ui.ctx());
    let enabled = ui.is_enabled();
    let base = Id::unique(id);
    let w = width.max(110.0);
    let mut out = None;

    ui.push_id(base, |ui| {
        let painter = ui.painter().clone();
        let font = theme::medium(13.5);
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, FIELD_HEIGHT), Sense::click());
        let popup_id = egui::Popup::default_response_id(&resp);
        let open = egui::Popup::is_id_open(ui.ctx(), popup_id);
        let hovered = enabled && (resp.hovered() || open);
        let focused = enabled && resp.has_focus();
        let radius = CornerRadius::same(FIELD_RADIUS as u8);

        painter.rect_filled(rect, radius, p.inset);
        let (stroke, glow) = if focused || open {
            (Stroke::new(1.5, p.primary), Some(Stroke::new(3.0, util::alpha(p.primary, 34))))
        } else if hovered {
            (Stroke::new(1.0, util::mix(p.outline_variant, p.outline, 0.7)), None)
        } else {
            (Stroke::new(1.0, p.outline_variant), None)
        };
        if let Some(glow) = glow {
            painter.rect_stroke(rect.expand(1.5), CornerRadius::same((FIELD_RADIUS + 1.5) as u8), glow, StrokeKind::Middle);
        }
        painter.rect_stroke(rect, radius, stroke, StrokeKind::Inside);

        // Selected label, truncated to the space left of the chevron.
        let label = options
            .iter()
            .find(|(v, _)| v == selected)
            .map(|(_, l)| l.as_str())
            .unwrap_or("");
        let text_rect = egui::Rect::from_min_max(
            egui::pos2(rect.left() + 12.0, rect.top()),
            egui::pos2(rect.right() - 30.0, rect.bottom()),
        );
        let galley = painter.layout(
            label.to_owned(),
            font.clone(),
            Color32::PLACEHOLDER,
            (text_rect.width()).max(10.0),
        );
        let text_h = galley.size().y.min(galley.rows.len() as f32 * 20.0);
        let pos = egui::pos2(text_rect.left(), text_rect.center().y - text_h * 0.5);
        painter.galley(pos, galley, if enabled { p.on_surface } else { util::alpha(p.on_surface, 96) });

        let chevron_rect = egui::Rect::from_center_size(
            egui::pos2(rect.right() - 16.0, rect.center().y),
            Vec2::splat(16.0),
        );
        let chevron_color = if open || hovered { p.on_surface } else { p.on_surface_variant };
        util::paint_icon(
            &painter,
            chevron_rect,
            if open { ph::CARET_UP } else { ph::CARET_DOWN },
            12.0,
            chevron_color,
            false,
        );

        let resp = if enabled {
            resp.on_hover_cursor(CursorIcon::PointingHand)
        } else {
            resp
        };

        let frame = Frame::new()
            .fill(p.floating)
            .corner_radius(12.0)
            .inner_margin(Margin::same(6))
            .stroke(Stroke::new(1.0, p.outline_variant))
            .shadow(egui::Shadow {
                offset: [0, 10],
                blur: 28,
                spread: 2,
                color: util::alpha(p.shadow, 140),
            });
        let response = egui::Popup::menu(&resp)
            .gap(6.0)
            .width(rect.width())
            .frame(frame)
            .show(|ui| {
                // The popup lives in its own Area/layer: paint rows with this
                // Ui's painter, not the outer page-layer painter captured above
                // (otherwise the popup frame would cover the row contents).
                let painter = ui.painter().clone();
                ui.spacing_mut().item_spacing.y = 2.0;
                let row_w = ui.available_width();
                for (value, label) in options {
                    let is_sel = value == selected;
                    let (row_rect, row_resp) =
                        ui.allocate_exact_size(Vec2::new(row_w, 34.0), Sense::click());
                    let row_hover = row_resp.hovered();
                    let row_r = CornerRadius::same(8);
                    if is_sel {
                        painter.rect_filled(row_rect, row_r, util::alpha(p.primary, 26));
                    } else if row_hover {
                        painter.rect_filled(row_rect, row_r, util::alpha(p.on_surface, 16));
                    }
                    let fg = if is_sel {
                        p.primary
                    } else if row_hover {
                        p.on_surface
                    } else {
                        p.on_surface_variant
                    };
                    let g = painter.layout_no_wrap(label.clone(), font.clone(), Color32::PLACEHOLDER);
                    let pos = egui::pos2(
                        row_rect.left() + 10.0,
                        row_rect.center().y - g.size().y * 0.5,
                    );
                    painter.galley(pos, g, fg);
                    if is_sel {
                        let check_rect = egui::Rect::from_center_size(
                            egui::pos2(row_rect.right() - 16.0, row_rect.center().y),
                            Vec2::splat(16.0),
                        );
                        util::paint_icon(&painter, check_rect, ph::CHECK, 14.0, p.primary, false);
                    }
                    let row_resp = row_resp.on_hover_cursor(CursorIcon::PointingHand);
                    if row_resp.clicked() {
                        out = Some(value.clone());
                    }
                }
            });
        let _ = response;
    });
    out
}

// ---------------------------------------------------------------------------
// Chip
// ---------------------------------------------------------------------------

const CHIP_HEIGHT: f32 = 30.0;
const CHIP_PAD: f32 = 12.0;

/// Filter chip; draws selected and hover states and returns its click response.
pub fn chip(ui: &mut Ui, text: &str, selected: bool) -> Response {
    let p = theme::palette(ui.ctx());
    let enabled = ui.is_enabled();
    let painter = ui.painter().clone();
    let font = theme::medium(12.5);
    let g = painter.layout_no_wrap(text.to_owned(), font, Color32::PLACEHOLDER);
    let w = (g.size().x + CHIP_PAD * 2.0).max(40.0);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, CHIP_HEIGHT), Sense::click());
    let hovered = enabled && resp.hovered();
    let pressed = enabled && resp.is_pointer_button_down_on();
    let focused = enabled && resp.has_focus();
    let radius = CornerRadius::same((CHIP_HEIGHT * 0.5) as u8);

    let (fill, stroke, fg) = if !enabled {
        (
            Color32::TRANSPARENT,
            Stroke::new(1.0, util::alpha(p.outline_variant, 150)),
            util::alpha(p.on_surface, 96),
        )
    } else if selected {
        let fill = if pressed {
            util::mix(p.primary, p.on_primary, 0.16)
        } else if hovered {
            util::mix(p.primary, p.on_primary, 0.08)
        } else {
            p.primary
        };
        (fill, Stroke::NONE, p.on_primary)
    } else if hovered {
        (
            util::alpha(p.on_surface, 14),
            Stroke::new(1.0, util::mix(p.outline_variant, p.outline, 0.6)),
            p.on_surface,
        )
    } else {
        (
            Color32::TRANSPARENT,
            Stroke::new(1.0, p.outline_variant),
            p.on_surface_variant,
        )
    };

    if fill != Color32::TRANSPARENT {
        painter.rect_filled(rect, radius, fill);
    }
    if stroke.width > 0.0 {
        painter.rect_stroke(rect, radius, stroke, StrokeKind::Inside);
    }
    if focused {
        util::focus_ring(&painter, rect, CHIP_HEIGHT * 0.5, util::alpha(p.focus, 190));
    }
    let pos = egui::pos2(
        rect.center().x - g.size().x * 0.5,
        rect.center().y - g.size().y * 0.5,
    );
    painter.galley(pos, g, fg);

    if enabled {
        resp.on_hover_cursor(CursorIcon::PointingHand)
    } else {
        resp
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{pos2, vec2, Event, FullOutput, Modifiers, PointerButton, RawInput, Rect};

    fn raw(events: Vec<Event>) -> RawInput {
        RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0))),
            events,
            ..Default::default()
        }
    }

    /// Regression: a widget following a text/search input in a horizontal row
    /// must land after the whole field, not inside its trailing padding.
    #[test]
    fn input_does_not_swallow_following_widget() {
        let ctx = egui::Context::default();
        let mut value = String::new();
        let mut before_x = f32::NAN;
        let mut after_x = f32::NAN;
        let mut label_left = f32::NAN;
        let mut full = ctx.run_ui(raw(vec![]), |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                before_x = ui.cursor().min.x;
                let _ = search_input(ui, "test-search", &mut value, "Search", 220.0);
                after_x = ui.cursor().min.x;
                let label = ui.label("Sort");
                label_left = label.rect.left();
            });
        });
        full.textures_delta.clear();
        let expected = before_x + 220.0 + 8.0;
        assert!(
            (after_x - expected).abs() <= 1.5,
            "cursor after search_input = {after_x}, expected {expected}"
        );
        assert!(
            label_left + 0.5 >= expected,
            "label at {label_left} overlaps field right edge {}",
            expected - 8.0
        );
    }

    /// Recursively search a shape (descending into `Shape::Vec`) for a rect
    /// filled with `fill`; returns true when found.
    fn has_rect_fill(shape: &egui::Shape, fill: Color32, radius: u8) -> bool {
        match shape {
            egui::Shape::Rect(r) => r.fill == fill && r.corner_radius == CornerRadius::same(radius),
            egui::Shape::Vec(v) => v.iter().any(|s| has_rect_fill(s, fill, radius)),
            _ => false,
        }
    }

    fn find_text<'a>(
        shapes: &'a [egui::epaint::ClippedShape],
        text: &str,
    ) -> Option<(usize, egui::Pos2, Color32)> {
        shapes.iter().enumerate().find_map(|(i, cs)| match &cs.shape {
            egui::Shape::Text(t) if t.galley.text() == text => {
                Some((i, t.pos, t.fallback_color))
            }
            _ => None,
        })
    }

    /// Regression: dropdown popup rows must be painted by the popup layer's
    /// painter (above the popup frame), and clicking a row must return it.
    #[test]
    fn dropdown_popup_rows_are_above_frame_and_clickable() {
        let ctx = egui::Context::default();
        let opts = vec![(0u32, "Alpha".to_string()), (1u32, "Beta".to_string())];
        let selected = 0u32;
        let mut picked: Option<u32> = None;
        let trigger = pos2(64.0, 19.0); // root ui starts at (0,0), trigger 128x38

        let mut run = |events: Vec<Event>| -> FullOutput {
            let mut out = None;
            let mut full = ctx.run_ui(raw(events), |ui| {
                out = dropdown(ui, "dd", &selected, &opts, 128.0);
            });
            full.textures_delta.clear();
            picked = out;
            full
        };

        let _ = run(vec![]);
        let _ = run(vec![
            Event::PointerMoved(trigger),
            Event::PointerButton {
                pos: trigger,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
        ]);
        let _ = run(vec![Event::PointerButton {
            pos: trigger,
            button: PointerButton::Primary,
            pressed: false,
            modifiers: Modifiers::NONE,
        }]);
        // Let the popup fade-in animation settle before inspecting shapes.
        let mut open = run(vec![Event::PointerMoved(pos2(120.0, 170.0))]);
        for _ in 0..40 {
            open = run(vec![Event::PointerMoved(pos2(120.0, 170.0))]);
        }

        let floating = crate::theme::Theme::build(
            0xF04D13,
            flclash_core::model::ColorStyle::Vivid,
            true,
            false,
        )
        .palette
        .floating;
        let frame_idx = open
            .shapes
            .iter()
            .position(|cs| has_rect_fill(&cs.shape, floating, 12));
        let frame_idx = frame_idx.expect("popup frame was not painted");
        let (beta_idx, beta_pos, beta_color) =
            find_text(&open.shapes, "Beta").expect("popup row 'Beta' was not painted");
        assert!(
            beta_idx > frame_idx,
            "popup row text painted before the popup frame (text {beta_idx}, frame {frame_idx})"
        );
        assert!(
            beta_color.a() > 200,
            "popup content should be fully opaque after fade-in, got {:?}",
            beta_color
        );

        // Click the "Beta" row.
        let click = pos2(beta_pos.x + 6.0, beta_pos.y + 8.0);
        let _ = run(vec![
            Event::PointerMoved(click),
            Event::PointerButton {
                pos: click,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
        ]);
        let _ = run(vec![Event::PointerButton {
            pos: click,
            button: PointerButton::Primary,
            pressed: false,
            modifiers: Modifiers::NONE,
        }]);
        assert_eq!(picked, Some(1), "clicking the Beta row must return Some(1)");
    }
}
