//! Settings page — owner: ui-pages-3 (G).
//!
//! Two-pane layout: a compact section menu on the left and the active
//! section's cards in a vertical scroll area on the right. Controls mutate
//! `ctx.settings` directly and announce the change through
//! `AppAction::SettingsChanged { apply }` (or the dedicated shell actions for
//! system proxy / autostart / Geo updates).
//!
//! Text inputs keep a local editing buffer that is validated and committed on
//! blur / Enter, so partially typed or invalid input never reaches
//! `AppSettings`. All changes flash a small "已保存" note in the page header.

mod advanced;
mod appearance;
mod general;
mod network;
mod tun;
mod widgets;

use std::time::Duration;

use eframe::egui::{
    self, pos2, Align, Align2, Color32, CursorIcon, FontId, Layout, Response, RichText, ScrollArea,
    Sense, Stroke, Ui, Vec2,
};
use egui_phosphor::regular as ph;
use flclash_core::helper::HelperStatus;
use flclash_core::model::{AppSettings, Lang};
use flclash_core::paths::Paths;

use crate::app::{AppAction, Page, PageCtx};
use crate::components;
use crate::i18n::tr;
use crate::theme::Palette;

use widgets::fade;

/// Sections shown in the settings menu. Public so `--demo` can deep-link.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SettingsSection {
    #[default]
    Appearance,
    General,
    Network,
    Tun,
    Advanced,
}

impl SettingsSection {
    pub const ALL: [SettingsSection; 5] = [
        Self::Appearance,
        Self::General,
        Self::Network,
        Self::Tun,
        Self::Advanced,
    ];

    pub fn label(self, lang: Lang) -> &'static str {
        match self {
            Self::Appearance => tr(lang, "外观", "Appearance"),
            Self::General => tr(lang, "通用", "General"),
            Self::Network => tr(lang, "网络", "Network"),
            Self::Tun => tr(lang, "TUN", "TUN"),
            Self::Advanced => tr(lang, "高级与资源", "Advanced"),
        }
    }

    /// Resolve a section from a demo-script name such as `"tun"` or `"appearance"`.
    /// Used by the shell's `--demo` runner (`SettingsSection(name)` step).
    pub fn from_name(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "appearance" | "theme" | "外观" => Some(Self::Appearance),
            "general" | "通用" => Some(Self::General),
            "network" | "代理" | "网络" => Some(Self::Network),
            "tun" => Some(Self::Tun),
            "advanced" | "resources" | "高级" | "资源" | "高级与资源" => {
                Some(Self::Advanced)
            }
            _ => None,
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Self::Appearance => ph::PALETTE,
            Self::General => ph::SLIDERS_HORIZONTAL,
            Self::Network => ph::GLOBE,
            Self::Tun => ph::PLUGS_CONNECTED,
            Self::Advanced => ph::WRENCH,
        }
    }
}

/// Text fields that keep an editing buffer. Their values are validated when
/// the field loses focus (or Enter is pressed).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Field {
    DelayUrl,
    DelayTimeout,
    MixedPort,
    TunMtu,
}

impl Field {
    /// Stable widget id / buffer key.
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::DelayUrl => "settings_delay_url",
            Self::DelayTimeout => "settings_delay_timeout",
            Self::MixedPort => "settings_mixed_port",
            Self::TunMtu => "settings_tun_mtu",
        }
    }

    /// Whether the change needs the running core to re-apply the config.
    pub(crate) fn apply(self) -> bool {
        matches!(self, Self::MixedPort | Self::TunMtu)
    }
}

/// Page-local state: active section, focus tracking for commit-on-blur and the
/// transient "saved" hint.
#[derive(Default)]
pub struct State {
    /// Active section (public for `--demo` deep links).
    pub section: SettingsSection,
    /// Which text field currently owns keyboard focus. Used to commit the
    /// buffer when the user leaves the section with a click on the menu.
    focus: Option<Field>,
    buf: EditBuf,
    saved_at: Option<i64>,
    synced: Option<SettingsSection>,
}

#[derive(Default)]
struct EditBuf {
    delay_url: String,
    delay_timeout: String,
    mixed_port: String,
    tun_mtu: String,
}

impl State {
    pub(crate) fn buffer_mut(&mut self, field: Field) -> &mut String {
        match field {
            Field::DelayUrl => &mut self.buf.delay_url,
            Field::DelayTimeout => &mut self.buf.delay_timeout,
            Field::MixedPort => &mut self.buf.mixed_port,
            Field::TunMtu => &mut self.buf.tun_mtu,
        }
    }

    /// Copy the persisted values into the editing buffers. Called whenever the
    /// active section changes so text fields always start from `AppSettings`.
    fn sync_buffers(&mut self, s: &AppSettings) {
        self.buf.delay_url = s.delay_test_url.clone();
        self.buf.delay_timeout = s.delay_test_timeout_ms.to_string();
        self.buf.mixed_port = s.mixed_port.to_string();
        self.buf.tun_mtu = s.tun_mtu.to_string();
    }

    /// Validate and write `field`'s buffer into `s`. Returns true when the
    /// persisted value changed.
    ///
    /// * Empty URL → revert to the previous value.
    /// * Non-numeric or out-of-range numbers → revert; valid numbers are
    ///   clamped to the allowed range (`1..=65535` port, `576..=65535` MTU,
    ///   `0..=60000` ms timeout, where 0 means the core default).
    pub(crate) fn commit_field(&mut self, field: Field, s: &mut AppSettings, now_ms: i64) -> bool {
        let mut changed = false;
        match field {
            Field::DelayUrl => {
                let raw = self.buf.delay_url.trim().to_string();
                if raw.is_empty() {
                    self.buf.delay_url = s.delay_test_url.clone();
                } else if raw != s.delay_test_url {
                    s.delay_test_url = raw.clone();
                    self.buf.delay_url = raw;
                    changed = true;
                } else {
                    self.buf.delay_url = raw;
                }
            }
            Field::DelayTimeout => {
                self.buf.delay_timeout = match self.buf.delay_timeout.trim().parse::<u64>() {
                    Ok(v) => {
                        let v = v.min(60_000);
                        if v != s.delay_test_timeout_ms {
                            s.delay_test_timeout_ms = v;
                            changed = true;
                        }
                        v.to_string()
                    }
                    Err(_) => s.delay_test_timeout_ms.to_string(),
                };
            }
            Field::MixedPort => {
                self.buf.mixed_port = match self.buf.mixed_port.trim().parse::<u32>() {
                    Ok(v) => {
                        let v = v.clamp(1, 65_535) as u16;
                        if v != s.mixed_port {
                            s.mixed_port = v;
                            changed = true;
                        }
                        v.to_string()
                    }
                    Err(_) => s.mixed_port.to_string(),
                };
            }
            Field::TunMtu => {
                self.buf.tun_mtu = match self.buf.tun_mtu.trim().parse::<u32>() {
                    Ok(v) => {
                        let v = v.clamp(576, 65_535);
                        if v != s.tun_mtu {
                            s.tun_mtu = v;
                            changed = true;
                        }
                        v.to_string()
                    }
                    Err(_) => s.tun_mtu.to_string(),
                };
            }
        }
        if changed {
            self.saved_at = Some(now_ms);
        }
        changed
    }
}

/// Everything a section renderer needs. Sections never touch `PageCtx`
/// directly, which keeps the borrows of `settings` / `actions` disjoint and
/// makes each section a pure function of `(ui, SectionCtx)`.
pub(crate) struct SectionCtx<'a> {
    pub(crate) lang: Lang,
    pub(crate) now_ms: i64,
    pub(crate) p: &'a Palette,
    pub(crate) paths: &'a Paths,
    pub(crate) settings: &'a mut AppSettings,
    pub(crate) actions: &'a mut Vec<AppAction>,
    pub(crate) st: &'a mut State,
    /// Privileged helper (TUN) status snapshot for this frame.
    pub(crate) helper: &'a HelperStatus,
    /// True while an install/uninstall elevation command is running.
    pub(crate) helper_busy: bool,
}

impl SectionCtx<'_> {
    /// Record `SettingsChanged { apply }` and flash the saved hint. `apply` is
    /// false for pure appearance / delay-test changes, true for anything that
    /// must be re-applied to the running core.
    pub(crate) fn changed(&mut self, apply: bool) {
        self.st.saved_at = Some(self.now_ms);
        self.actions.push(AppAction::SettingsChanged { apply });
    }

    /// Commit a buffered text field; persists only when the value changed.
    pub(crate) fn commit(&mut self, field: Field) {
        if self.st.commit_field(field, self.settings, self.now_ms) {
            self.actions.push(AppAction::SettingsChanged {
                apply: field.apply(),
            });
        }
    }

    /// Flash the saved hint without a `SettingsChanged` (the dedicated shell
    /// actions persist the setting themselves).
    pub(crate) fn note_saved(&mut self) {
        self.st.saved_at = Some(self.now_ms);
    }
}

/// Settings page entry point.
pub fn ui(ui: &mut Ui, cx: &mut PageCtx, state: &mut State) {
    let th = cx.theme;
    let p = &th.palette;
    let lang = cx.lang;
    let now_ms = cx.now_ms;

    // Text fields always start from the persisted settings for the active
    // section (after switching sections, a demo deep link, ...).
    if state.synced != Some(state.section) {
        state.sync_buffers(cx.settings);
        state.synced = Some(state.section);
    }
    let prev_focus = state.focus.take();

    components::page_header(
        ui,
        tr(lang, "设置", "Settings"),
        Some(tr(
            lang,
            "外观、网络与内核选项，修改会立即保存并生效",
            "Appearance, network and core options — changes are saved and applied instantly",
        )),
        |ui| saved_hint(ui, p, lang, state.saved_at, now_ms),
    );

    let total_w = ui.available_width();
    let body_h = ui.available_height().max(240.0);
    let menu_w = if total_w >= 720.0 { 172.0 } else { 132.0 };
    let gap = 12.0;
    let spacing = ui.spacing().item_spacing.x;
    // menu + spacing + gap + spacing + hairline + spacing + gap + spacing
    let right_start = menu_w + 2.0 * gap + 1.0 + 4.0 * spacing;
    let right_w = (total_w - right_start).max(240.0);

    let mut switch_to: Option<SettingsSection> = None;
    let mut open_about = false;

    ui.horizontal(|ui| {
        // ---- Left section menu -------------------------------------------
        ui.allocate_ui_with_layout(
            Vec2::new(menu_w, body_h),
            Layout::top_down(Align::Min),
            |ui| {
                ui.add_space(2.0);
                for section in SettingsSection::ALL {
                    let selected = section == state.section;
                    if menu_item(ui, p, section, selected, lang).clicked() && !selected {
                        switch_to = Some(section);
                    }
                    ui.add_space(4.0);
                }
                // Footer pinned to the bottom of the column.
                ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                    ui.add_space(2.0);
                    if about_link(ui, p, lang).clicked() {
                        open_about = true;
                    }
                });
            },
        );

        ui.add_space(gap);
        let (line_rect, _) = ui.allocate_exact_size(Vec2::new(1.0, body_h), Sense::hover());
        ui.painter().rect_filled(
            egui::Rect::from_min_size(line_rect.min, Vec2::new(1.0, body_h)),
            0.0,
            p.divider,
        );
        ui.add_space(gap);

        // ---- Right section content ---------------------------------------
        ui.allocate_ui_with_layout(
            Vec2::new(right_w, body_h),
            Layout::top_down(Align::Min),
            |ui| {
                ScrollArea::vertical()
                    .id_salt("settings_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let mut sx = SectionCtx {
                            lang,
                            now_ms,
                            p,
                            paths: cx.paths,
                            settings: &mut *cx.settings,
                            actions: &mut *cx.actions,
                            st: state,
                            helper: &cx.helper,
                            helper_busy: cx.helper_busy,
                        };
                        let section = sx.st.section;
                        match section {
                            SettingsSection::Appearance => appearance::ui(ui, &mut sx),
                            SettingsSection::General => general::ui(ui, &mut sx),
                            SettingsSection::Network => network::ui(ui, &mut sx),
                            SettingsSection::Tun => tun::ui(ui, &mut sx),
                            SettingsSection::Advanced => advanced::ui(ui, &mut sx),
                        }
                        ui.add_space(6.0);
                    });
            },
        );
    });

    // Leaving the section with a click on the menu (or the About footer) while
    // a text field is focused: commit the buffer before switching, because the
    // old field is not rendered any more and can no longer observe blur.
    if switch_to.is_some() || open_about {
        if let Some(field) = prev_focus {
            if state.commit_field(field, cx.settings, now_ms) {
                cx.actions.push(AppAction::SettingsChanged {
                    apply: field.apply(),
                });
            }
        }
    }
    if let Some(section) = switch_to {
        if section != state.section {
            state.section = section;
        }
    }
    if open_about {
        cx.actions.push(AppAction::SwitchPage(Page::About));
    }
}

/// Slim "已保存" hint in the page header, holding for ~2.2 s and fading out.
fn saved_hint(ui: &mut Ui, p: &Palette, lang: Lang, saved_at: Option<i64>, now_ms: i64) {
    let Some(saved_at) = saved_at else { return };
    let elapsed = (now_ms - saved_at).max(0) as f32 / 1000.0;
    const HOLD: f32 = 2.2;
    const FADE: f32 = 0.4;
    if elapsed >= HOLD + FADE {
        return;
    }
    let alpha = if elapsed > HOLD {
        ((HOLD + FADE - elapsed) / FADE).clamp(0.0, 1.0)
    } else {
        1.0
    };
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 5.0;
        ui.label(
            RichText::new(ph::CHECK_CIRCLE)
                .size(15.0)
                .color(fade(p.success, alpha)),
        );
        ui.label(
            RichText::new(tr(lang, "已保存", "Saved"))
                .size(12.5)
                .color(fade(p.on_surface_variant, alpha)),
        );
    });
    ui.ctx().request_repaint_after(Duration::from_millis(60));
}

/// One section item in the left menu: tonal pill when selected, subtle hover
/// wash otherwise, icon + label.
fn menu_item(
    ui: &mut Ui,
    p: &Palette,
    section: SettingsSection,
    selected: bool,
    lang: Lang,
) -> Response {
    let (rect, resp) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 38.0), Sense::click());
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    let hovered = resp.hovered();
    let fill = if selected {
        p.primary_container
    } else if hovered {
        fade(p.on_surface, 0.07)
    } else {
        Color32::TRANSPARENT
    };
    if fill != Color32::TRANSPARENT {
        ui.painter().rect_filled(rect, 12.0, fill);
    }
    if resp.has_focus() {
        ui.painter().rect_stroke(
            rect,
            12.0,
            Stroke::new(1.5, p.primary),
            egui::StrokeKind::Inside,
        );
    }
    let icon_color = if selected {
        p.primary
    } else {
        p.on_surface_variant
    };
    let text_color = if selected {
        p.on_primary_container
    } else if hovered {
        p.on_surface
    } else {
        p.on_surface_variant
    };
    let center_y = rect.center().y;
    ui.painter().text(
        pos2(rect.left() + 13.0, center_y),
        Align2::LEFT_CENTER,
        section.icon(),
        FontId::proportional(16.0),
        icon_color,
    );
    ui.painter().text(
        pos2(rect.left() + 40.0, center_y),
        Align2::LEFT_CENTER,
        section.label(lang),
        FontId::proportional(13.5),
        text_color,
    );
    resp
}

/// Footer entry that jumps to the About page, with the app version on the
/// right so the menu bottom never feels empty.
fn about_link(ui: &mut Ui, p: &Palette, lang: Lang) -> Response {
    let (rect, resp) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 36.0), Sense::click());
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    if resp.hovered() {
        ui.painter()
            .rect_filled(rect, 12.0, fade(p.on_surface, 0.07));
    }
    if resp.has_focus() {
        ui.painter().rect_stroke(
            rect,
            12.0,
            Stroke::new(1.5, p.primary),
            egui::StrokeKind::Inside,
        );
    }
    let color = if resp.hovered() {
        p.on_surface
    } else {
        p.on_surface_variant
    };
    let center_y = rect.center().y;
    ui.painter().text(
        pos2(rect.left() + 13.0, center_y),
        Align2::LEFT_CENTER,
        ph::INFO,
        FontId::proportional(15.0),
        color,
    );
    ui.painter().text(
        pos2(rect.left() + 40.0, center_y),
        Align2::LEFT_CENTER,
        tr(lang, "关于", "About"),
        FontId::proportional(13.0),
        color,
    );
    ui.painter().text(
        pos2(rect.right() - 12.0, center_y),
        Align2::RIGHT_CENTER,
        concat!("v", env!("CARGO_PKG_VERSION")),
        FontId::proportional(11.5),
        p.on_surface_variant,
    );
    resp
}
