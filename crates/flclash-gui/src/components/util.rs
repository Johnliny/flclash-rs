//! Shared paint helpers for the hand-painted widgets in this module.

use std::sync::Arc;

use eframe::egui::{Color32, CornerRadius, FontId, Galley, Painter, Pos2, Rect, Stroke, Vec2};

use crate::theme;

/// Gap between an icon glyph and its label.
pub(crate) const ICON_GAP: f32 = 6.0;

/// Lay out a phosphor glyph without wrapping. The colour is left as a
/// placeholder so callers can paint the same galley in a state-dependent
/// colour.
pub(crate) fn icon_galley(painter: &Painter, icon: &str, size: f32, fill: bool) -> Arc<Galley> {
    let font = if fill { theme::icon_fill(size) } else { theme::icon(size) };
    painter.layout_no_wrap(icon.to_owned(), font, Color32::PLACEHOLDER)
}

/// Lay out a single line of text in the given font.
pub(crate) fn text_galley(painter: &Painter, text: &str, font: FontId) -> Arc<Galley> {
    painter.layout_no_wrap(text.to_owned(), font, Color32::PLACEHOLDER)
}

/// Paint a single icon glyph centred inside `rect`.
pub(crate) fn paint_icon(painter: &Painter, rect: Rect, icon: &str, size: f32, color: Color32, fill: bool) {
    let galley = icon_galley(painter, icon, size, fill);
    let pos = Pos2::new(rect.center().x - galley.size().x * 0.5, rect.center().y - galley.size().y * 0.5);
    painter.galley(pos, galley, color);
}

/// Paint a single icon glyph with an explicit vertical offset (used where a
/// neighbouring text baseline needs the glyph nudged by a pixel or two).
pub(crate) fn paint_icon_at(painter: &Painter, center: Pos2, icon: &str, size: f32, color: Color32, fill: bool, dy: f32) {
    let galley = icon_galley(painter, icon, size, fill);
    let pos = Pos2::new(center.x - galley.size().x * 0.5, center.y - galley.size().y * 0.5 + dy);
    painter.galley(pos, galley, color);
}

/// An icon + label pair laid out at a shared baseline so the two stay aligned
/// whatever layout the caller sits in.
pub(crate) struct IconText {
    icon: Option<Arc<Galley>>,
    text: Arc<Galley>,
    gap: f32,
    trailing_icon: bool,
}

impl IconText {
    pub(crate) fn new(
        painter: &Painter,
        text: &str,
        font: FontId,
        icon: Option<&str>,
        icon_size: f32,
        gap: f32,
    ) -> Self {
        let icon = icon.filter(|i| !i.is_empty()).map(|i| icon_galley(painter, i, icon_size, false));
        let trailing_icon = icon.is_some() && icon_is_trailing(icon.as_ref());
        Self {
            icon,
            text: text_galley(painter, text, font),
            gap,
            trailing_icon,
        }
    }

    pub(crate) fn size(&self) -> Vec2 {
        let text = self.text.size();
        match &self.icon {
            Some(icon) => Vec2::new(icon.size().x + self.gap + text.x, text.y.max(icon.size().y)),
            None => text,
        }
    }

    /// Paint the pair centred on `center`, in `color`.
    pub(crate) fn paint_centered(&self, painter: &Painter, center: Pos2, color: Color32) {
        let size = self.size();
        let mut x = center.x - size.x * 0.5;
        let icon_pos = |x: f32, icon: &Arc<Galley>| {
            Pos2::new(x, center.y - icon.size().y * 0.5)
        };
        if self.trailing_icon {
            let text_pos = Pos2::new(x, center.y - self.text.size().y * 0.5);
            painter.galley(text_pos, self.text.clone(), color);
            x += self.text.size().x + self.gap;
            if let Some(icon) = &self.icon {
                painter.galley(icon_pos(x, icon), icon.clone(), color);
            }
        } else {
            if let Some(icon) = &self.icon {
                painter.galley(icon_pos(x, icon), icon.clone(), color);
                x += icon.size().x + self.gap;
            }
            let text_pos = Pos2::new(x, center.y - self.text.size().y * 0.5);
            painter.galley(text_pos, self.text.clone(), color);
        }
    }

}

/// Some icons read better after the label (an arrow on the far side); detect
/// those by codepoint so every button gets the same treatment.
fn icon_is_trailing(icon: Option<&Arc<Galley>>) -> bool {
    let Some(icon) = icon else { return false };
    let text: String = icon.text().chars().take(1).collect();
    let arrows = [
        egui_phosphor::regular::ARROW_RIGHT,
        egui_phosphor::regular::ARROW_LEFT,
        egui_phosphor::regular::CARET_RIGHT,
        egui_phosphor::regular::CARET_LEFT,
        egui_phosphor::regular::ARROW_UP_RIGHT,
    ];
    arrows.iter().any(|a| *a == text)
}

/// Standard keyboard-focus halo drawn just outside a control.
pub(crate) fn focus_ring(painter: &Painter, rect: Rect, radius: f32, color: Color32) {
    let r = CornerRadius::same((radius + 1.5).min(255.0) as u8);
    painter.rect_stroke(rect.expand(1.5), r, Stroke::new(1.5, color), eframe::egui::StrokeKind::Middle);
}

/// Blend `overlay` over `base` by `t` in 0..=1 (opaque mix).
pub(crate) fn mix(base: Color32, overlay: Color32, t: f32) -> Color32 {
    theme::mix(base, overlay, t)
}

/// Copy `color` with a new alpha.
pub(crate) fn alpha(color: Color32, a: u8) -> Color32 {
    theme::with_alpha(color, a)
}

/// True when `text` contains any CJK ideograph or CJK punctuation. Overlay
/// chrome (cancel labels, close tooltips) has no language parameter, so it is
/// derived from the localized strings the caller passes in.
pub(crate) fn has_cjk(text: &str) -> bool {
    text.chars()
        .any(|c| ('\u{3400}'..='\u{9fff}').contains(&c) || ('\u{3000}'..='\u{303f}').contains(&c))
}
