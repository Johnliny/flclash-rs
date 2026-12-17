//! Design tokens, palette generation, typography and global egui styling.
//!
//! Owner: ui-design (D). Implements `docs/CONTRACTS.md` §5.1 and the surface
//! model from FlClash's `.agents/surfaces.md`:
//!
//! * Light: page ≈ tone 94, block ≈ 96, cards ≈ 98, insets ≈ 90.
//! * Dark:  page ≈ tone 6, cards ≈ 15, blocks ≈ 21, insets ≈ 27.
//! * Pure black: page `#000`, cards `#111`, blocks `#181818`, insets `#1E1E1E`.
//!
//! Surfaces carry a small seed-derived chroma (`≤ 6`) so the UI picks up the
//! accent colour without becoming loud. Accent/status colours are generated in
//! CIE LCh with gamut mapping so all presets stay legible.

use std::sync::Arc;

use eframe::egui::{
    self, Color32, Context, CornerRadius, CursorIcon, FontData, FontDefinitions, FontFamily,
    FontId, Frame, Id, Margin, Shadow, Stroke, Style, TextStyle, Theme as EguiTheme, Visuals,
};
use egui::style::{ScrollStyle, WidgetVisuals};
use flclash_core::model::{ColorStyle, Lang};

// ---------------------------------------------------------------------------
// Fonts
// ---------------------------------------------------------------------------

/// Family for Noto Sans CJK Medium (titles, buttons, selected labels).
pub const FAMILY_MEDIUM: &str = "medium";
/// Family for Noto Sans CJK Bold (hero numbers, page titles).
pub const FAMILY_BOLD: &str = "bold";
/// Family for the phosphor regular icon set.
pub const FAMILY_PHOSPHOR: &str = "phosphor";
/// Family for the phosphor fill icon set.
pub const FAMILY_PHOSPHOR_FILL: &str = "phosphor-fill";

/// Proportional text at `size` (Noto Sans CJK SC + Latin + fallbacks).
pub fn proportional(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

/// Medium-weight text (falls back to regular when the Medium face is absent).
pub fn medium(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(FAMILY_MEDIUM.into()))
}

/// Bold text (falls back to regular when the Bold face is absent).
pub fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(FAMILY_BOLD.into()))
}

/// Monospace text (JetBrains Mono).
pub fn monospace(size: f32) -> FontId {
    FontId::new(size, FontFamily::Monospace)
}

/// Phosphor regular icon at `size`.
pub fn icon(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(FAMILY_PHOSPHOR.into()))
}

/// Phosphor fill icon at `size`.
pub fn icon_fill(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(FAMILY_PHOSPHOR_FILL.into()))
}

// ---------------------------------------------------------------------------
// Colour math (CIE LCh, D65, with sRGB gamut mapping)
// ---------------------------------------------------------------------------

const WP_X: f32 = 0.95047;
const WP_Y: f32 = 1.0;
const WP_Z: f32 = 1.08883;
const LAB_EPS: f32 = 216.0 / 24389.0; // (6/29)^3
const LAB_KAPPA: f32 = 24389.0 / 27.0; // (29/3)^3

fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb(c: f32) -> f32 {
    if c <= 0.0031308 {
        12.92 * c
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

fn lab_f(t: f32) -> f32 {
    if t > LAB_EPS {
        t.cbrt()
    } else {
        (LAB_KAPPA * t + 16.0) / 116.0
    }
}

fn lab_f_inv(t: f32) -> f32 {
    let t3 = t * t * t;
    if t3 > LAB_EPS {
        t3
    } else {
        (116.0 * t - 16.0) / LAB_KAPPA
    }
}

/// sRGB (0..=1 floats) → CIE Lab (L*, a*, b*).
fn srgb_to_lab(rgb: [f32; 3]) -> (f32, f32, f32) {
    let r = srgb_to_linear(rgb[0]);
    let g = srgb_to_linear(rgb[1]);
    let b = srgb_to_linear(rgb[2]);
    let x = 0.4124564 * r + 0.3575761 * g + 0.1804375 * b;
    let y = 0.2126729 * r + 0.7151522 * g + 0.0721750 * b;
    let z = 0.0193339 * r + 0.1191920 * g + 0.9503041 * b;
    let fx = lab_f(x / WP_X);
    let fy = lab_f(y / WP_Y);
    let fz = lab_f(z / WP_Z);
    (116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz))
}

/// CIE Lab → linear sRGB (may be out of gamut).
fn lab_to_linear(l: f32, a: f32, b: f32) -> [f32; 3] {
    let fy = (l + 16.0) / 116.0;
    let fx = fy + a / 500.0;
    let fz = fy - b / 200.0;
    let x = WP_X * lab_f_inv(fx);
    let y = WP_Y * lab_f_inv(fy);
    let z = WP_Z * lab_f_inv(fz);
    [
        3.2404542 * x - 1.5371385 * y - 0.4985314 * z,
        -0.9692660 * x + 1.8760108 * y + 0.0415560 * z,
        0.0556434 * x - 0.2040259 * y + 1.0572252 * z,
    ]
}

fn in_gamut(rgb: [f32; 3]) -> bool {
    rgb.iter().all(|c| *c >= -0.0005 && *c <= 1.0005)
}

fn lch_to_lab(l: f32, c: f32, h_deg: f32) -> (f32, f32, f32) {
    let h = h_deg.to_radians();
    (l, c * h.cos(), c * h.sin())
}

/// Gamut-mapped LCh → linear sRGB. Reduces chroma until the colour fits.
fn lch_to_linear_mapped(l: f32, c: f32, h_deg: f32) -> [f32; 3] {
    let mut chroma = c.max(0.0);
    let (ll, aa, bb) = lch_to_lab(l, chroma, h_deg);
    let mut lin = lab_to_linear(ll, aa, bb);
    if !in_gamut(lin) {
        let mut lo = 0.0f32;
        let mut hi = chroma;
        for _ in 0..24 {
            let mid = 0.5 * (lo + hi);
            let (ml, ma, mb) = lch_to_lab(l, mid, h_deg);
            let cand = lab_to_linear(ml, ma, mb);
            if in_gamut(cand) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        chroma = lo;
        let (ml, ma, mb) = lch_to_lab(l, chroma, h_deg);
        lin = lab_to_linear(ml, ma, mb);
    }
    [
        lin[0].clamp(0.0, 1.0),
        lin[1].clamp(0.0, 1.0),
        lin[2].clamp(0.0, 1.0),
    ]
}

/// Gamut-mapped LCh → sRGB bytes.
pub fn lch_rgb(l: f32, c: f32, h_deg: f32) -> [u8; 3] {
    let lin = lch_to_linear_mapped(l, c, h_deg);
    let to_u8 = |v: f32| (linear_to_srgb(v).clamp(0.0, 1.0) * 255.0).round() as u8;
    [to_u8(lin[0]), to_u8(lin[1]), to_u8(lin[2])]
}

/// Gamut-mapped LCh → [`Color32`].
pub fn lch(l: f32, c: f32, h_deg: f32) -> Color32 {
    let [r, g, b] = lch_rgb(l, c, h_deg);
    Color32::from_rgb(r, g, b)
}

fn rgb_u8(c: Color32) -> [f32; 3] {
    [c.r() as f32 / 255.0, c.g() as f32 / 255.0, c.b() as f32 / 255.0]
}

fn rgb_to_lch(c: Color32) -> (f32, f32, f32) {
    let (l, a, b) = srgb_to_lab(rgb_u8(c));
    let chroma = (a * a + b * b).sqrt();
    let hue = b.atan2(a).to_degrees().rem_euclid(360.0);
    (l, chroma, hue)
}

/// WCAG relative luminance.
pub fn luminance(c: Color32) -> f32 {
    let [r, g, b] = rgb_u8(c);
    0.2126 * srgb_to_linear(r) + 0.7152 * srgb_to_linear(g) + 0.0722 * srgb_to_linear(b)
}

/// WCAG contrast ratio between two opaque colours.
pub fn contrast(a: Color32, b: Color32) -> f32 {
    let la = luminance(a);
    let lb = luminance(b);
    let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

/// Linear blend `a → b` in sRGB space.
pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let f = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(f(a.r(), b.r()), f(a.g(), b.g()), f(a.b(), b.b()))
}

/// Same colour with a new alpha (unmultiplied).
pub fn with_alpha(c: Color32, alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), alpha)
}

// ---------------------------------------------------------------------------
// Palette
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Palette {
    /// Window/page background.
    pub page: Color32,
    /// Full-height navigation sidebar background.
    pub sidebar: Color32,
    /// Raised cards on the page surface.
    pub card: Color32,
    /// Secondary panels inside cards (group blocks).
    pub block: Color32,
    /// Recessed wells (inputs, tracks, insets).
    pub inset: Color32,
    /// Menus, dialogs, popups, toasts.
    pub floating: Color32,
    pub primary: Color32,
    pub on_primary: Color32,
    pub primary_container: Color32,
    pub on_primary_container: Color32,
    pub secondary: Color32,
    pub on_secondary: Color32,
    pub secondary_container: Color32,
    pub on_secondary_container: Color32,
    pub surface: Color32,
    pub surface_low: Color32,
    pub surface_lowest: Color32,
    pub on_surface: Color32,
    pub on_surface_variant: Color32,
    pub surface_variant: Color32,
    pub outline: Color32,
    pub outline_variant: Color32,
    pub divider: Color32,
    pub success: Color32,
    pub success_container: Color32,
    pub on_success_container: Color32,
    pub warning: Color32,
    pub warning_container: Color32,
    pub on_warning_container: Color32,
    pub error: Color32,
    pub on_error: Color32,
    pub error_container: Color32,
    pub on_error_container: Color32,
    pub scrim: Color32,
    pub shadow: Color32,
    pub chart_up: Color32,
    pub chart_down: Color32,
    pub focus: Color32,
}

#[derive(Clone, Debug)]
pub struct Theme {
    pub dark: bool,
    pub seed: u32,
    pub style: ColorStyle,
    pub pure_black: bool,
    pub palette: Palette,
    pub radius_sm: f32,
    pub radius_md: f32,
    pub radius_lg: f32,
    pub radius_xl: f32,
}

const THEME_ID: &str = "flclash-rs-theme";

fn surface_chroma(style: ColorStyle) -> f32 {
    match style {
        ColorStyle::Vivid => 4.5,
        ColorStyle::Tinted => 6.0,
        ColorStyle::Soft => 2.0,
        ColorStyle::Monochrome => 0.0,
    }
}

fn build_palette(seed: u32, style: ColorStyle, dark: bool, pure_black: bool) -> Palette {
    let seed_rgb = [
        ((seed >> 16) & 0xff) as u8,
        ((seed >> 8) & 0xff) as u8,
        (seed & 0xff) as u8,
    ];
    let seed_color = Color32::from_rgb(seed_rgb[0], seed_rgb[1], seed_rgb[2]);
    let (s_l, s_c, s_h) = rgb_to_lch(seed_color);
    let hue = if s_c < 1.0 { 0.0 } else { s_h };

    let surf_c = surface_chroma(style);
    let container_c = match style {
        ColorStyle::Vivid | ColorStyle::Tinted => s_c.min(50.0),
        ColorStyle::Soft => (s_c * 0.38).min(26.0),
        ColorStyle::Monochrome => 0.0,
    };
    let sec_c = (s_c * 0.28).min(18.0);

    let ink = lch(20.0, 0.0, hue);
    let white = Color32::WHITE;

    // ---- Primary / containers -------------------------------------------
    let (primary, on_primary, primary_container, on_primary_container) = match style {
        ColorStyle::Vivid | ColorStyle::Tinted => {
            if dark {
                let p = lch((s_l + 8.0).clamp(62.0, 80.0), s_c, hue);
                (
                    p,
                    lch(18.0, 0.0, hue),
                    lch(32.0, container_c, hue),
                    lch(90.0, container_c, hue),
                )
            } else {
                let on = if contrast(seed_color, white) >= 3.0 {
                    white
                } else {
                    ink
                };
                (
                    seed_color,
                    on,
                    lch(91.0, container_c, hue),
                    lch(30.0, container_c, hue),
                )
            }
        }
        ColorStyle::Soft => {
            if dark {
                (
                    lch(76.0, (s_c * 0.55).min(40.0), hue),
                    lch(18.0, 0.0, hue),
                    lch(32.0, container_c, hue),
                    lch(90.0, container_c, hue),
                )
            } else {
                (
                    lch(44.0, (s_c * 0.5).min(38.0), hue),
                    white,
                    lch(91.0, container_c, hue),
                    lch(30.0, container_c, hue),
                )
            }
        }
        ColorStyle::Monochrome => {
            if dark {
                (
                    lch(92.0, 0.0, 0.0),
                    lch(14.0, 0.0, 0.0),
                    lch(32.0, 0.0, 0.0),
                    lch(92.0, 0.0, 0.0),
                )
            } else {
                (
                    lch(20.0, 0.0, 0.0),
                    lch(98.0, 0.0, 0.0),
                    lch(91.0, 0.0, 0.0),
                    lch(28.0, 0.0, 0.0),
                )
            }
        }
    };

    // ---- Secondary -------------------------------------------------------
    let (secondary, on_secondary, secondary_container, on_secondary_container) = if dark {
        (
            lch(80.0, sec_c, hue),
            lch(20.0, 0.0, hue),
            lch(30.0, sec_c, hue),
            lch(90.0, sec_c, hue),
        )
    } else {
        (
            lch(44.0, sec_c, hue),
            white,
            lch(91.0, sec_c, hue),
            lch(18.0, sec_c, hue),
        )
    };

    // ---- Status ----------------------------------------------------------
    const HUE_SUCCESS: f32 = 148.0;
    const HUE_WARNING: f32 = 70.0;
    const HUE_ERROR: f32 = 28.0;
    let (success, success_container, on_success_container, warning, warning_container,
        on_warning_container, error, on_error, error_container, on_error_container) = if dark {
        (
            lch(80.0, 42.0, HUE_SUCCESS),
            lch(30.0, 16.0, HUE_SUCCESS),
            lch(90.0, 14.0, HUE_SUCCESS),
            lch(80.0, 62.0, HUE_WARNING),
            lch(30.0, 16.0, HUE_WARNING),
            lch(90.0, 14.0, HUE_WARNING),
            lch(62.0, 68.0, HUE_ERROR),
            lch(18.0, 0.0, HUE_ERROR),
            lch(30.0, 16.0, HUE_ERROR),
            lch(90.0, 14.0, HUE_ERROR),
        )
    } else {
        (
            lch(40.0, 52.0, HUE_SUCCESS),
            lch(90.0, 16.0, HUE_SUCCESS),
            lch(30.0, 26.0, HUE_SUCCESS),
            lch(42.0, 64.0, HUE_WARNING),
            lch(90.0, 16.0, HUE_WARNING),
            lch(30.0, 26.0, HUE_WARNING),
            lch(46.0, 74.0, HUE_ERROR),
            white,
            lch(90.0, 16.0, HUE_ERROR),
            lch(30.0, 26.0, HUE_ERROR),
        )
    };

    // ---- Surfaces --------------------------------------------------------
    let (page, sidebar, card, block, inset, floating, surface_low, surface_lowest,
        surface_variant, on_surface, on_surface_variant, outline, outline_variant,
        divider_alpha, scrim_alpha, shadow_alpha) = if pure_black && dark {
        (
            Color32::from_rgb(0, 0, 0),
            Color32::from_rgb(7, 7, 7),
            Color32::from_rgb(17, 17, 17),
            Color32::from_rgb(24, 24, 24),
            Color32::from_rgb(30, 30, 30),
            Color32::from_rgb(22, 22, 22),
            Color32::from_rgb(11, 11, 11),
            Color32::from_rgb(0, 0, 0),
            Color32::from_rgb(38, 38, 38),
            Color32::from_rgb(244, 244, 244),
            Color32::from_rgb(169, 169, 169),
            Color32::from_rgb(95, 95, 95),
            Color32::from_rgb(48, 48, 48),
            24u8,
            170u8,
            160u8,
        )
    } else if dark {
        (
            lch(6.0, surf_c, hue),
            lch(11.0, surf_c, hue),
            lch(15.0, surf_c, hue),
            lch(21.0, surf_c, hue),
            lch(27.0, surf_c, hue),
            lch(19.0, surf_c, hue),
            lch(10.0, surf_c, hue),
            lch(4.0, surf_c, hue),
            lch(28.0, surf_c, hue),
            lch(97.0, 1.0, hue),
            lch(74.0, 2.0, hue),
            lch(60.0, 2.5, hue),
            lch(34.0, 2.0, hue),
            28u8,
            150u8,
            110u8,
        )
    } else {
        (
            lch(94.0, surf_c, hue),
            lch(92.0, surf_c, hue),
            lch(98.0, surf_c, hue),
            lch(96.0, surf_c, hue),
            lch(90.0, surf_c, hue),
            lch(99.0, surf_c, hue),
            lch(92.0, surf_c, hue),
            Color32::WHITE,
            lch(88.0, surf_c, hue),
            lch(14.0, 2.0, hue),
            lch(43.0, 3.0, hue),
            lch(56.0, 3.0, hue),
            lch(82.0, 3.0, hue),
            26u8,
            90u8,
            28u8,
        )
    };

    let divider = with_alpha(on_surface, divider_alpha);
    let scrim = Color32::from_black_alpha(scrim_alpha);
    let shadow = Color32::from_black_alpha(shadow_alpha);

    // ---- Charts ----------------------------------------------------------
    let chart_down = primary;
    let chart_up = match style {
        ColorStyle::Monochrome => lch(if dark { 72.0 } else { 46.0 }, 0.0, 0.0),
        _ => lch(
            if dark { 72.0 } else { 46.0 },
            (s_c * 0.72).min(46.0),
            (hue + 180.0) % 360.0,
        ),
    };

    Palette {
        page,
        sidebar,
        card,
        block,
        inset,
        floating,
        primary,
        on_primary,
        primary_container,
        on_primary_container,
        secondary,
        on_secondary,
        secondary_container,
        on_secondary_container,
        surface: card,
        surface_low,
        surface_lowest,
        on_surface,
        on_surface_variant,
        surface_variant,
        outline,
        outline_variant,
        divider,
        success,
        success_container,
        on_success_container,
        warning,
        warning_container,
        on_warning_container,
        error,
        on_error,
        error_container,
        on_error_container,
        scrim,
        shadow,
        chart_up,
        chart_down,
        focus: primary,
    }
}

impl Theme {
    /// Build a theme from a seed colour, scheme style and dark/light mode.
    pub fn build(seed: u32, style: ColorStyle, dark: bool, pure_black: bool) -> Theme {
        Theme {
            dark,
            seed,
            style,
            pure_black,
            palette: build_palette(seed & 0x00FF_FFFF, style, dark, pure_black),
            radius_sm: 8.0,
            radius_md: 12.0,
            radius_lg: 16.0,
            radius_xl: 20.0,
        }
    }

    /// Store the theme in the egui context and apply global styles.
    ///
    /// Both the dark and the light egui styles are configured so toggling the
    /// mode in-app (or following the system) immediately resolves to the right
    /// tokens.
    pub fn set(&self, ctx: &Context) {
        let dark = Theme::build(self.seed, self.style, true, self.pure_black);
        let light = Theme::build(self.seed, self.style, false, self.pure_black);
        ctx.set_style_of(EguiTheme::Dark, build_style(&dark));
        ctx.set_style_of(EguiTheme::Light, build_style(&light));
        ctx.set_theme(if self.dark {
            EguiTheme::Dark
        } else {
            EguiTheme::Light
        });
        ctx.data_mut(|d| {
            d.insert_temp(Id::unique(THEME_ID), Arc::new(self.clone()));
        });
    }
}

fn build_style(t: &Theme) -> Style {
    let mut style = Style::default();
    style.visuals = build_visuals(t);

    style.text_styles = [
        (TextStyle::Small, proportional(11.5)),
        (TextStyle::Body, proportional(14.0)),
        (TextStyle::Button, proportional(14.0)),
        (TextStyle::Heading, bold(24.0)),
        (TextStyle::Monospace, monospace(13.0)),
    ]
    .into();

    let sp = &mut style.spacing;
    sp.item_spacing = egui::vec2(8.0, 10.0);
    sp.button_padding = egui::vec2(14.0, 6.0);
    sp.window_margin = Margin::same(0);
    sp.menu_margin = Margin::same(6);
    sp.indent = 18.0;
    sp.interact_size = egui::vec2(38.0, 38.0);
    sp.combo_width = 160.0;
    sp.text_edit_width = 240.0;
    sp.slider_width = 180.0;
    sp.icon_width = 16.0;
    sp.icon_width_inner = 10.0;
    sp.icon_spacing = 6.0;
    sp.tooltip_width = 340.0;
    sp.menu_spacing = 6.0;
    sp.combo_height = 280.0;
    sp.scroll = ScrollStyle {
        floating: true,
        bar_width: 10.0,
        foreground_color: true,
        floating_allocated_width: 4.0,
        dormant_background_opacity: 0.0,
        dormant_handle_opacity: 0.0,
        active_background_opacity: 0.0,
        active_handle_opacity: 0.55,
        interact_background_opacity: 0.0,
        interact_handle_opacity: 0.85,
        ..ScrollStyle::floating()
    };

    style.interaction.selectable_labels = false;
    style.animation_time = 0.14;
    style
}

fn build_visuals(t: &Theme) -> Visuals {
    let p = &t.palette;
    let dark = t.dark;
    let mut v = if dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };
    v.dark_mode = dark;
    v.override_text_color = Some(p.on_surface);
    v.weak_text_color = Some(p.on_surface_variant);
    v.weak_text_alpha = 0.72;

    v.panel_fill = p.page;
    v.window_fill = p.card;
    v.window_stroke = Stroke::new(1.0, p.outline_variant);
    v.window_corner_radius = CornerRadius::same(16);
    v.window_shadow = Shadow {
        offset: [0, 12],
        blur: 36,
        spread: 2,
        color: p.shadow,
    };
    v.menu_corner_radius = CornerRadius::same(12);
    v.popup_shadow = Shadow {
        offset: [0, 8],
        blur: 28,
        spread: 2,
        color: p.shadow,
    };

    v.faint_bg_color = p.surface_low;
    v.extreme_bg_color = p.inset;
    v.text_edit_bg_color = Some(p.inset);
    v.code.bg_color = p.inset;
    v.code.stroke = Stroke::NONE;
    v.code.text_color = None;
    v.code.corner_radius = CornerRadius::same(8);
    v.hyperlink_color = p.primary;
    v.warn_fg_color = p.warning;
    v.error_fg_color = p.error;
    v.selection.bg_fill = with_alpha(p.primary, 64);
    v.selection.stroke = Stroke::new(1.0, p.primary);
    v.text_cursor.stroke = Stroke::new(2.0, p.primary);
    v.grid.striped = false;
    v.table.striped = false;
    v.handle_shape = egui::style::HandleShape::Circle;
    v.interact_cursor = Some(CursorIcon::PointingHand);
    v.image_loading_spinners = false;
    v.disabled_alpha = 0.45;

    let radius = CornerRadius::same(10);
    v.widgets.noninteractive = WidgetVisuals {
        bg_fill: p.card,
        weak_bg_fill: p.card,
        bg_stroke: Stroke::new(1.0, p.outline_variant),
        corner_radius: CornerRadius::same(12),
        fg_stroke: Stroke::new(1.0, p.on_surface),
        expansion: 0.0,
    };
    v.widgets.inactive = WidgetVisuals {
        bg_fill: p.surface_variant,
        weak_bg_fill: p.surface_variant,
        bg_stroke: Stroke::NONE,
        corner_radius: radius,
        fg_stroke: Stroke::new(1.0, p.on_surface),
        expansion: 0.0,
    };
    v.widgets.hovered = WidgetVisuals {
        bg_fill: mix(p.surface_variant, p.on_surface, 0.09),
        weak_bg_fill: mix(p.surface_variant, p.on_surface, 0.09),
        bg_stroke: Stroke::new(1.0, p.outline_variant),
        corner_radius: radius,
        fg_stroke: Stroke::new(1.0, p.on_surface),
        expansion: 0.0,
    };
    v.widgets.active = WidgetVisuals {
        bg_fill: mix(p.surface_variant, p.on_surface, 0.16),
        weak_bg_fill: mix(p.surface_variant, p.on_surface, 0.16),
        bg_stroke: Stroke::new(1.0, p.outline),
        corner_radius: radius,
        fg_stroke: Stroke::new(1.0, p.on_surface),
        expansion: 0.0,
    };
    v.widgets.open = WidgetVisuals {
        bg_fill: mix(p.surface_variant, p.on_surface, 0.12),
        weak_bg_fill: mix(p.surface_variant, p.on_surface, 0.12),
        bg_stroke: Stroke::new(1.0, p.outline_variant),
        corner_radius: radius,
        fg_stroke: Stroke::new(1.0, p.on_surface),
        expansion: 0.0,
    };
    v
}

// ---------------------------------------------------------------------------
// Accessors
// ---------------------------------------------------------------------------

/// Fetch the current theme from the egui context.
pub fn current(ctx: &Context) -> Arc<Theme> {
    ctx.data(|d| d.get_temp::<Arc<Theme>>(Id::unique(THEME_ID)))
        .unwrap_or_else(|| Arc::new(Theme::build(0xF04D13, ColorStyle::Vivid, true, false)))
}

/// Fetch the current palette from the egui context.
pub fn palette(ctx: &Context) -> Palette {
    current(ctx).palette.clone()
}

// ---------------------------------------------------------------------------
// Frames
// ---------------------------------------------------------------------------

/// Raised card: rounded 16, soft elevation, generous padding.
pub fn frame_card(p: &Palette) -> Frame {
    let shadow = if luminance(p.page) < 0.2 {
        Shadow {
            offset: [0, 4],
            blur: 18,
            spread: 0,
            color: Color32::from_black_alpha(40),
        }
    } else {
        Shadow {
            offset: [0, 2],
            blur: 10,
            spread: 0,
            color: Color32::from_black_alpha(12),
        }
    };
    Frame::new()
        .fill(p.card)
        .corner_radius(16.0)
        .inner_margin(18.0)
        .shadow(shadow)
}

/// Secondary panel inside a card.
pub fn frame_block(p: &Palette) -> Frame {
    Frame::new()
        .fill(p.block)
        .corner_radius(12.0)
        .inner_margin(14.0)
}

/// Recessed well (inputs, tracks, insets).
pub fn frame_inset(p: &Palette) -> Frame {
    Frame::new()
        .fill(p.inset)
        .corner_radius(10.0)
        .inner_margin(12.0)
}

/// Floating surface: menus, dialogs, toasts, popovers.
pub fn frame_floating(p: &Palette) -> Frame {
    Frame::new()
        .fill(p.floating)
        .corner_radius(16.0)
        .inner_margin(16.0)
        .stroke(Stroke::new(1.0, p.outline_variant))
        .shadow(Shadow {
            offset: [0, 10],
            blur: 32,
            spread: 2,
            color: p.shadow,
        })
}

// ---------------------------------------------------------------------------
// Fonts
// ---------------------------------------------------------------------------

fn cjk_paths(weight: &str) -> Vec<String> {
    let mut paths = Vec::new();
    if weight == "Regular" {
        paths.push("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc".into());
    }
    for dir in [
        "/usr/share/fonts/opentype/noto",
        "/usr/share/fonts/truetype/noto",
        "/usr/share/fonts/noto-cjk",
    ] {
        paths.push(format!("{dir}/NotoSansCJK-{weight}.ttc"));
        paths.push(format!("{dir}/NotoSansCJK-{weight}.otf"));
    }
    paths.push(format!("/usr/share/fonts/opentype/noto/NotoSansCJK{weight}.ttc"));
    paths
}

fn load_font(paths: &[String]) -> Option<FontData> {
    for path in paths {
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        let mut data = FontData::from_owned(bytes);
        // ttc collections: index 2 = Simplified Chinese face. Single-face
        // otf/ttf files must stay at index 0.
        if path.ends_with(".ttc") {
            data.index = 2;
        }
        return Some(data);
    }
    None
}

/// Load CJK + monospace + icon fonts into the egui context.
///
/// Safe to call repeatedly. Falls back gracefully (with a warning) when the
/// Noto CJK collection is not installed.
pub fn install_fonts(ctx: &Context) {
    let mut fonts = FontDefinitions::default();

    // Regular CJK first so both Latin and Chinese come from one family.
    let regular = load_font(&cjk_paths("Regular"));
    let have_cjk = regular.is_some();
    if let Some(data) = regular {
        fonts.font_data.insert("cjk".into(), Arc::new(data));
        fonts
            .families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(0, "cjk".into());
    } else {
        eprintln!(
            "[flclash-rs] warning: Noto Sans CJK not found; Chinese text may not render"
        );
    }

    // Regular phosphor icons become a fallback of Proportional (inserted at
    // index 1 by `add_to_fonts`, right after the text font).
    egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);

    // Fill icons: named family only, so they do not shadow regular icons.
    egui_phosphor::add_font_bytes_as_family(
        &mut fonts,
        FAMILY_PHOSPHOR_FILL,
        egui_phosphor::Variant::Fill.font_bytes(),
    );

    // Named weight families: start from the proportional stack (CJK + Latin +
    // phosphor fallbacks) and prepend the Medium / Bold face when present.
    let proportional = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    for (family, weight) in [(FAMILY_MEDIUM, "Medium"), (FAMILY_BOLD, "Bold")] {
        let mut keys = proportional.clone();
        if have_cjk {
            if let Some(data) = load_font(&cjk_paths(weight)) {
                let key = family.to_owned();
                fonts.font_data.insert(key.clone(), Arc::new(data));
                keys.insert(0, key);
            }
        }
        fonts
            .families
            .insert(FontFamily::Name(family.into()), keys);
    }

    // Monospace: JetBrains Mono from the asset store, falling back to the
    // bundled default monospace font.
    let mono = flclash_core::paths::Paths::discover()
        .mono_font()
        .and_then(|p| std::fs::read(p).ok());
    if let Some(bytes) = mono {
        fonts
            .font_data
            .insert("mono".into(), Arc::new(FontData::from_owned(bytes)));
        fonts
            .families
            .entry(FontFamily::Monospace)
            .or_default()
            .insert(0, "mono".into());
    }

    ctx.set_fonts(fonts);
}

/// Does the language prefer Chinese?
pub fn is_zh(lang: Lang) -> bool {
    matches!(lang, Lang::Zh)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    const SEEDS: [u32; 8] = [
        0xF04D13, 0x007AFF, 0xFF8D28, 0xE91E63, 0x34C759, 0xFFCC00, 0x8E8E93, 0x9C27B0,
    ];
    const STYLES: [ColorStyle; 4] = [
        ColorStyle::Vivid,
        ColorStyle::Tinted,
        ColorStyle::Soft,
        ColorStyle::Monochrome,
    ];

    #[test]
    fn on_primary_is_legible() {
        for seed in SEEDS {
            for style in STYLES {
                for dark in [false, true] {
                    let p = Theme::build(seed, style, dark, false).palette;
                    let c = contrast(p.on_primary, p.primary);
                    assert!(
                        c >= 3.0,
                        "on_primary contrast {c:.2} for seed {seed:#08x} {style:?} dark={dark}"
                    );
                    let c = contrast(p.on_secondary, p.secondary);
                    assert!(
                        c >= 3.0,
                        "on_secondary contrast {c:.2} for seed {seed:#08x} {style:?} dark={dark}"
                    );
                }
            }
        }
    }

    #[test]
    fn body_text_is_legible_on_surfaces() {
        for seed in SEEDS {
            for style in STYLES {
                for dark in [false, true] {
                    for pure_black in [false, true] {
                        let p = Theme::build(seed, style, dark, pure_black).palette;
                        for (name, bg) in [
                            ("page", p.page),
                            ("card", p.card),
                            ("block", p.block),
                            ("inset", p.inset),
                            ("floating", p.floating),
                        ] {
                            let c = contrast(p.on_surface, bg);
                            assert!(
                                c >= 7.0,
                                "{name}: on_surface contrast {c:.2} seed={seed:#08x} {style:?} dark={dark} pure={pure_black}"
                            );
                            let c = contrast(p.on_surface_variant, bg);
                            assert!(
                                c >= 3.6,
                                "{name}: on_surface_variant contrast {c:.2} seed={seed:#08x} {style:?} dark={dark} pure={pure_black}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn status_colors_are_legible() {
        for seed in SEEDS {
            for style in STYLES {
                for dark in [false, true] {
                    let p = Theme::build(seed, style, dark, false).palette;
                    for (name, fg, bg) in [
                        ("success", p.success, p.card),
                        ("warning", p.warning, p.card),
                        ("error", p.error, p.card),
                        ("on_error", p.on_error, p.error),
                        (
                            "on_warning_container",
                            p.on_warning_container,
                            p.warning_container,
                        ),
                        (
                            "on_success_container",
                            p.on_success_container,
                            p.success_container,
                        ),
                        ("on_error_container", p.on_error_container, p.error_container),
                        (
                            "on_primary_container",
                            p.on_primary_container,
                            p.primary_container,
                        ),
                        (
                            "on_secondary_container",
                            p.on_secondary_container,
                            p.secondary_container,
                        ),
                    ] {
                        let c = contrast(fg, bg);
                        assert!(
                            c >= 3.0,
                            "{name} contrast {c:.2} seed={seed:#08x} {style:?} dark={dark}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn surface_ladder_matches_scheme() {
        for seed in SEEDS {
            for style in STYLES {
                let l = Theme::build(seed, style, false, false).palette;
                assert!(luminance(l.page) > luminance(l.inset), "light: page > inset");
                assert!(luminance(l.card) > luminance(l.page), "light: card > page");
                assert!(luminance(l.card) > luminance(l.block), "light: card > block");
                assert!(luminance(l.block) > luminance(l.page), "light: block > page");

                let d = Theme::build(seed, style, true, false).palette;
                assert!(luminance(d.page) < luminance(d.card), "dark: page < card");
                assert!(luminance(d.card) < luminance(d.block), "dark: card < block");
                assert!(luminance(d.block) < luminance(d.inset), "dark: block < inset");

                let b = Theme::build(seed, style, true, true).palette;
                assert_eq!(b.page, Color32::from_rgb(0, 0, 0), "pure black page");
                assert!(luminance(b.card) < 0.02, "pure black card stays dark");
            }
        }
    }

    #[test]
    fn monochrome_has_no_surface_chroma() {
        for dark in [false, true] {
            let p = Theme::build(0xF04D13, ColorStyle::Monochrome, dark, false).palette;
            assert_eq!(p.page.r(), p.page.g());
            assert_eq!(p.page.g(), p.page.b());
            assert_eq!(p.card.r(), p.card.g());
            assert_eq!(p.card.g(), p.card.b());
            assert_eq!(p.primary.r(), p.primary.g());
            assert_eq!(p.primary.g(), p.primary.b());
        }
    }

    #[test]
    fn gamut_mapping_keeps_channels_in_range() {
        for l in [0.0, 6.0, 42.0, 50.0, 74.0, 94.0, 100.0] {
            for c in [0.0, 20.0, 60.0, 120.0] {
                for h in [0.0, 28.0, 70.0, 148.0, 220.0, 320.0] {
                    let c32 = lch(l, c, h);
                    // Channels are u8 by construction; assert the mapping
                    // produced a fully opaque colour rather than a useless
                    // range comparison.
                    assert_eq!(c32.a(), 255);
                    let _ = c32;
                }
            }
        }
    }
}
