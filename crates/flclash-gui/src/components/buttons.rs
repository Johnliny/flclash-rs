//! Buttons: filled, tonal, outlined, text, danger and icon-only variants.
//!
//! All variants are hand-painted so they share the same height, radius,
//! icon/label alignment and hover/pressed/focus states.

use eframe::egui::{Color32, CornerRadius, CursorIcon, Response, Sense, Stroke, StrokeKind, Ui, Vec2};

use crate::theme::{self, Palette};

use super::util::{self, IconText};

const HEIGHT: f32 = 36.0;
const RADIUS: f32 = HEIGHT * 0.5;
const PAD_X: f32 = 16.0;
const PAD_X_TEXT: f32 = 12.0;
const LABEL_SIZE: f32 = 14.0;
const ICON_SIZE: f32 = 16.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Primary,
    Tonal,
    Outlined,
    Text,
    Danger,
}

struct Look {
    fill: Color32,
    fill_hover: Color32,
    fill_pressed: Color32,
    stroke: Stroke,
    stroke_hover: Stroke,
    fg: Color32,
}

fn look(p: &Palette, kind: Kind) -> Look {
    match kind {
        Kind::Primary => Look {
            fill: p.primary,
            fill_hover: util::mix(p.primary, p.on_primary, 0.10),
            fill_pressed: util::mix(p.primary, p.on_primary, 0.20),
            stroke: Stroke::NONE,
            stroke_hover: Stroke::NONE,
            fg: p.on_primary,
        },
        Kind::Tonal => Look {
            fill: p.secondary_container,
            fill_hover: util::mix(p.secondary_container, p.on_secondary_container, 0.08),
            fill_pressed: util::mix(p.secondary_container, p.on_secondary_container, 0.16),
            stroke: Stroke::NONE,
            stroke_hover: Stroke::NONE,
            fg: p.on_secondary_container,
        },
        Kind::Outlined => Look {
            fill: Color32::TRANSPARENT,
            fill_hover: util::alpha(p.primary, 20),
            fill_pressed: util::alpha(p.primary, 38),
            stroke: Stroke::new(1.0, util::mix(p.outline_variant, p.outline, 0.55)),
            stroke_hover: Stroke::new(1.0, util::mix(p.outline, p.primary, 0.35)),
            fg: p.primary,
        },
        Kind::Text => Look {
            fill: Color32::TRANSPARENT,
            fill_hover: util::alpha(p.primary, 18),
            fill_pressed: util::alpha(p.primary, 34),
            stroke: Stroke::NONE,
            stroke_hover: Stroke::NONE,
            fg: p.primary,
        },
        Kind::Danger => Look {
            fill: p.error,
            fill_hover: util::mix(p.error, p.on_error, 0.10),
            fill_pressed: util::mix(p.error, p.on_error, 0.20),
            stroke: Stroke::NONE,
            stroke_hover: Stroke::NONE,
            fg: p.on_error,
        },
    }
}

fn button(ui: &mut Ui, text: &str, icon: Option<&str>, kind: Kind) -> Response {
    let p = theme::palette(ui.ctx());
    let enabled = ui.is_enabled();
    let painter = ui.painter().clone();

    let content = IconText::new(
        &painter,
        text,
        theme::medium(LABEL_SIZE),
        icon,
        ICON_SIZE,
        util::ICON_GAP,
    );
    let pad = if kind == Kind::Text && icon.is_none() { PAD_X_TEXT } else { PAD_X };
    let width = (content.size().x + pad * 2.0).max(52.0);
    let (rect, mut resp) = ui.allocate_exact_size(Vec2::new(width, HEIGHT), Sense::click());

    let hovered = enabled && resp.hovered();
    let pressed = enabled && resp.is_pointer_button_down_on();
    let focused = enabled && resp.has_focus();

    let (fill, fg, stroke) = if !enabled {
        let subtle = matches!(kind, Kind::Outlined | Kind::Text);
        if subtle {
            let stroke = if kind == Kind::Outlined {
                Stroke::new(1.0, util::alpha(p.outline_variant, 150))
            } else {
                Stroke::NONE
            };
            (Color32::TRANSPARENT, util::alpha(p.on_surface, 96), stroke)
        } else {
            (util::alpha(p.on_surface, 24), util::alpha(p.on_surface, 104), Stroke::NONE)
        }
    } else {
        let l = look(&p, kind);
        let fill = if pressed {
            l.fill_pressed
        } else if hovered {
            l.fill_hover
        } else {
            l.fill
        };
        let stroke = if hovered { l.stroke_hover } else { l.stroke };
        (fill, l.fg, stroke)
    };

    let radius = CornerRadius::same(RADIUS as u8);
    if fill != Color32::TRANSPARENT {
        painter.rect_filled(rect, radius, fill);
    }
    if stroke.width > 0.0 {
        painter.rect_stroke(rect, radius, stroke, StrokeKind::Inside);
    }
    if focused {
        util::focus_ring(&painter, rect, RADIUS, util::alpha(p.focus, 190));
    }
    content.paint_centered(&painter, rect.center(), fg);

    if enabled {
        resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    }
    resp
}

/// Filled pill button for the main action on a screen or card.
pub fn primary_button(ui: &mut Ui, text: &str, icon: Option<&str>) -> Response {
    button(ui, text, icon, Kind::Primary)
}

/// Tinted secondary button for complementary actions.
pub fn tonal_button(ui: &mut Ui, text: &str, icon: Option<&str>) -> Response {
    button(ui, text, icon, Kind::Tonal)
}

/// Low-emphasis button with a hairline outline.
pub fn outlined_button(ui: &mut Ui, text: &str, icon: Option<&str>) -> Response {
    button(ui, text, icon, Kind::Outlined)
}

/// Borderless button for dense rows and inline actions.
pub fn text_button(ui: &mut Ui, text: &str, icon: Option<&str>) -> Response {
    button(ui, text, icon, Kind::Text)
}

/// Destructive filled button (delete, close all, disconnect).
pub fn danger_button(ui: &mut Ui, text: &str, icon: Option<&str>) -> Response {
    button(ui, text, icon, Kind::Danger)
}

fn icon_button_impl(ui: &mut Ui, icon: &str, tooltip: &str, tonal: bool) -> Response {
    let p = theme::palette(ui.ctx());
    let enabled = ui.is_enabled();
    let painter = ui.painter().clone();
    const SIZE: f32 = 36.0;
    const RADIUS: f32 = 10.0;

    let (rect, mut resp) = ui.allocate_exact_size(Vec2::splat(SIZE), Sense::click());
    let hovered = enabled && resp.hovered();
    let pressed = enabled && resp.is_pointer_button_down_on();
    let focused = enabled && resp.has_focus();

    let (fill, fg) = if !enabled {
        (
            Color32::TRANSPARENT,
            util::alpha(p.on_surface, 96),
        )
    } else if tonal {
        let base = p.primary_container;
        let hover = util::mix(base, p.on_primary_container, 0.08);
        let press = util::mix(base, p.on_primary_container, 0.16);
        let fill = if pressed {
            press
        } else if hovered {
            hover
        } else {
            base
        };
        (fill, p.on_primary_container)
    } else if pressed {
        (util::alpha(p.on_surface, 32), p.on_surface)
    } else if hovered {
        (util::alpha(p.on_surface, 18), p.on_surface)
    } else {
        (Color32::TRANSPARENT, p.on_surface_variant)
    };

    let radius = CornerRadius::same(RADIUS as u8);
    if fill != Color32::TRANSPARENT {
        painter.rect_filled(rect, radius, fill);
    }
    if focused {
        util::focus_ring(&painter, rect, RADIUS, util::alpha(p.focus, 190));
    }
    util::paint_icon(&painter, rect, icon, 18.0, fg, false);

    if enabled {
        resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    }
    if !tooltip.is_empty() {
        resp = resp.on_hover_text(tooltip);
    }
    resp
}

/// Square, borderless icon button with a rounded hover wash and tooltip.
pub fn icon_button(ui: &mut Ui, icon: &str, tooltip: &str) -> Response {
    icon_button_impl(ui, icon, tooltip, false)
}

/// Square icon button on a primary-container fill (e.g. hero actions).
pub fn icon_button_tonal(ui: &mut Ui, icon: &str, tooltip: &str) -> Response {
    icon_button_impl(ui, icon, tooltip, true)
}

/// A small round icon-only button used inside dense cards; kept for pages
/// that want a compact hit target without a tooltip.
#[allow(dead_code)]
pub fn icon_button_small(ui: &mut Ui, icon: &str, tooltip: &str) -> Response {
    let p = theme::palette(ui.ctx());
    let enabled = ui.is_enabled();
    let painter = ui.painter().clone();
    let (rect, mut resp) = ui.allocate_exact_size(Vec2::splat(28.0), Sense::click());
    let hovered = enabled && resp.hovered();
    let focused = enabled && resp.has_focus();
    if hovered {
        painter.circle_filled(rect.center(), 14.0, util::alpha(p.on_surface, 18));
    }
    if focused {
        util::focus_ring(&painter, rect, 14.0, util::alpha(p.focus, 190));
    }
    let fg = if hovered { p.on_surface } else { p.on_surface_variant };
    util::paint_icon(&painter, rect, icon, 15.0, fg, false);
    if enabled {
        resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    }
    if !tooltip.is_empty() {
        resp = resp.on_hover_text(tooltip);
    }
    resp
}
