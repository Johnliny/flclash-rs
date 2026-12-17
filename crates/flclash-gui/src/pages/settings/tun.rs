//! TUN / 虚拟网卡 — transparent network-layer takeover. Toggling or changing
//! any TUN option while the core is running re-applies the whole configuration
//! (`apply = true`) and can briefly interrupt existing connections.

use eframe::egui::{self, RichText, Ui};
use egui_phosphor::regular as ph;
use flclash_core::helper::{HelperState, HelperStatus};
use flclash_core::model::{Lang, TunStack};
use flclash_core::system::privilege::{self, PrivilegeLevel, PrivilegeStatus};

use crate::app::AppAction;
use crate::components;
use crate::i18n::tr;
use crate::theme::Palette;

use super::widgets::{
    fade, footnote, hairline, notice, segmented_field, text_row, toggle, Tone, CARD_GAP,
};
use super::{Field, SectionCtx};

fn preview_point(ui: &mut Ui, color: egui::Color32, text: &str) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let (rect, _) = ui.allocate_exact_size(egui::Vec2::new(5.0, 16.0), egui::Sense::hover());
        let c = rect.center();
        ui.painter().circle_filled(c, 2.5, color);
        ui.add(egui::Label::new(egui::RichText::new(text).size(12.5)).wrap());
    });
}

/// Localized name of the current privilege level for the TUN status row.
fn privilege_name(lang: Lang, level: PrivilegeLevel) -> &'static str {
    match level {
        PrivilegeLevel::Root => tr(lang, "root", "root"),
        PrivilegeLevel::CapNetAdmin => tr(lang, "CAP_NET_ADMIN", "CAP_NET_ADMIN"),
        PrivilegeLevel::Unprivileged => tr(lang, "普通用户", "standard user"),
    }
}

/// Hover detail for the privilege row: effective UID and whether
/// `CAP_NET_ADMIN` is actually effective in this process.
fn privilege_tooltip(lang: Lang, status: &PrivilegeStatus) -> String {
    let cap = if status.has_net_admin {
        tr(lang, "已授予", "granted")
    } else {
        tr(lang, "未授予", "not granted")
    };
    format!(
        "euid = {} · {}{}",
        status.euid,
        tr(lang, "CAP_NET_ADMIN：", "CAP_NET_ADMIN: "),
        cap,
    )
}

// ---------------------------------------------------------------------------
// Privilege row model
// ---------------------------------------------------------------------------

/// Which variant of the compact privilege row applies to this process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PrivilegeRowKind {
    /// The app process itself runs as root or holds `CAP_NET_ADMIN`.
    Root,
    /// The app is unprivileged, but the helper service starts the core as
    /// root, so TUN is usable.
    Helper,
    /// Unprivileged with no usable helper: TUN cannot work.
    Unprivileged,
}

/// Pure view model for the privilege row below the amber banner. Built by
/// [`privilege_model`] and rendered verbatim.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PrivilegeModel {
    pub kind: PrivilegeRowKind,
    /// Hover detail: effective UID + `CAP_NET_ADMIN` state.
    pub tooltip: String,
    /// Single subtle success line for `Root` / `Helper`.
    pub line: Option<String>,
    /// Warning strip title for `Unprivileged`.
    pub title: Option<String>,
    /// Warning strip hint for `Unprivileged`.
    pub hint: Option<String>,
}

/// Decide how the current process may configure TUN.
///
/// The helper only matters when the process itself is unprivileged: root (or
/// `CAP_NET_ADMIN`) keeps its existing subtle line, and a helper that is not
/// running leaves the regular warning strip in place (the card above explains
/// how to install/start it).
pub(crate) fn privilege_model(
    status: &PrivilegeStatus,
    helper: &HelperStatus,
    lang: Lang,
) -> PrivilegeModel {
    let name = privilege_name(lang, status.level);
    let prefix = tr(lang, "当前权限：", "Current privileges: ");
    let tooltip = privilege_tooltip(lang, status);

    if status.level != PrivilegeLevel::Unprivileged {
        return PrivilegeModel {
            kind: PrivilegeRowKind::Root,
            tooltip,
            line: Some(format!(
                "{prefix}{name}{}",
                tr(lang, " · 可配置 TUN", " · TUN configurable"),
            )),
            title: None,
            hint: None,
        };
    }

    if helper.can_use() {
        return PrivilegeModel {
            kind: PrivilegeRowKind::Helper,
            tooltip,
            line: Some(format!(
                "{prefix}{name} · {}{}{}",
                tr(
                    lang,
                    "通过特权服务运行内核",
                    "core runs via the privileged helper"
                ),
                tr(lang, "，", ", "),
                tr(lang, "TUN 可用", "TUN available"),
            )),
            title: None,
            hint: None,
        };
    }

    PrivilegeModel {
        kind: PrivilegeRowKind::Unprivileged,
        tooltip,
        line: None,
        title: Some(format!("{prefix}{name}")),
        hint: Some(
            tr(
                lang,
                "TUN 需要 root 或 CAP_NET_ADMIN；以 sudo 启动，或关闭 TUN 使用代理端口",
                "TUN needs root or CAP_NET_ADMIN; start with sudo or keep TUN off and use the mixed port",
            )
            .to_string(),
        ),
    }
}

/// Runtime privilege status for TUN.
///
/// TUN needs `root` or `CAP_NET_ADMIN`; the core cannot create the adapter
/// without it. The amber banner above explains the feature and the re-apply
/// caveat, while this compact row tells the user what *this process* currently
/// has so they can tell whether TUN can work at all:
///
/// * root / `CAP_NET_ADMIN`: one quiet success line (unchanged);
/// * unprivileged but the helper service is running: one quiet success line
///   saying TUN works through the helper — the warning strip would be
///   misleading here;
/// * otherwise: a light warning-toned strip (icon + title + exact hint) so the
///   limitation is visible at a glance without competing with the banner.
///
/// Reads the real host state; it is read-only and safe in synthetic demos.
fn privilege_row(ui: &mut Ui, p: &Palette, lang: Lang, helper: &HelperStatus) {
    let status = privilege::status();
    let model = privilege_model(&status, helper, lang);
    match model.kind {
        PrivilegeRowKind::Root | PrivilegeRowKind::Helper => {
            // Subtle secondary line: `[shield-check] 当前权限：...`.
            let line = model.line.unwrap_or_default();
            let resp = ui
                .horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.label(RichText::new(ph::SHIELD_CHECK).size(14.0).color(p.success));
                    ui.add(
                        egui::Label::new(
                            RichText::new(line).size(12.5).color(p.on_surface_variant),
                        )
                        .wrap(),
                    );
                })
                .response;
            resp.on_hover_text(model.tooltip);
        }
        PrivilegeRowKind::Unprivileged => {
            // Warning-toned compact strip: icon + title, hint underneath (wraps at
            // narrow widths). The tinted fill is much lighter than the amber banner so
            // the two read as primary notice + secondary status.
            let title = model.title.unwrap_or_default();
            let hint = model.hint.unwrap_or_default();
            let strip = egui::Frame::new()
                .fill(fade(p.warning, 0.10))
                .stroke(egui::Stroke::new(1.0, fade(p.warning, 0.32)))
                .corner_radius(12.0)
                .inner_margin(egui::Margin::symmetric(12, 10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    // Top-aligned so the icon sits on the title line, not between the two.
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        // Icon sits on the title line; the text column carries title + hint.
                        ui.vertical(|ui| {
                            ui.add_space(1.0);
                            ui.label(
                                RichText::new(ph::SHIELD_WARNING)
                                    .size(16.0)
                                    .color(p.warning),
                            );
                        });
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            ui.add(
                                egui::Label::new(
                                    RichText::new(title).size(13.0).strong().color(p.on_surface),
                                )
                                .wrap(),
                            );
                            ui.add(
                                egui::Label::new(
                                    RichText::new(hint).size(12.0).color(p.on_surface_variant),
                                )
                                .wrap(),
                            );
                        });
                    });
                });
            strip.response.on_hover_text(model.tooltip);
        }
    }
}

// ---------------------------------------------------------------------------
// Privileged helper service
// ---------------------------------------------------------------------------

/// Visual tone of the helper status block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HelperTone {
    Success,
    Warning,
    Muted,
}

/// Pure view model for the "Privileged helper" card: one helper state → copy,
/// icon, tone and button visibility. Built by [`helper_row_model`] and
/// rendered verbatim, so every state is covered by unit tests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HelperRowModel {
    pub tone: HelperTone,
    pub icon: &'static str,
    pub title: String,
    pub hint: String,
    /// Secondary muted line: helper version (running) or the last error.
    pub detail: Option<String>,
    /// Hover detail (helper/host core hashes and paths for `CoreMismatch`).
    pub tooltip: Option<String>,
    /// Label/icon of the install button; `None` when the helper is running.
    pub install_label: Option<String>,
    pub install_icon: Option<&'static str>,
    pub install_enabled: bool,
    /// Uninstall is offered when a unit or a leftover socket exists.
    pub uninstall_visible: bool,
    pub uninstall_enabled: bool,
    /// Shown when the helper binary is missing (install/uninstall would fail).
    pub missing_bin_hint: Option<String>,
    /// Terminal fallback command for when the authorization prompt is unavailable.
    pub manual_hint: String,
}

/// Shorten a hash for display: first 12 characters + ellipsis. Short values
/// (e.g. `protocol 1`) are shown as-is; an empty value becomes an em dash.
fn short_hash(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return "—".to_string();
    }
    let mut chars = trimmed.chars();
    let head: String = chars.by_ref().take(12).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

/// Collapse an error string into one compact line (trim + single spaces).
fn normalize_detail(value: &str) -> Option<String> {
    let text = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

/// Label for the install action: first install vs. reinstall.
fn helper_install_label(state: &HelperState, lang: Lang) -> &'static str {
    match state {
        HelperState::NotInstalled | HelperState::Running => {
            tr(lang, "安装特权服务", "Install helper")
        }
        HelperState::InstalledNotRunning | HelperState::CoreMismatch { .. } => {
            tr(lang, "重新安装", "Reinstall")
        }
    }
}

/// Path shown in the manual fallback command (`flclash-rs-helper` when unknown).
fn helper_bin_display(status: &HelperStatus) -> String {
    status
        .helper_bin
        .as_deref()
        .map(|bin| bin.display().to_string())
        .unwrap_or_else(|| "flclash-rs-helper".to_string())
}

/// Terminal fallback shown under the action buttons.
fn helper_manual_hint(status: &HelperStatus, lang: Lang) -> String {
    format!(
        "{}sudo {} install",
        tr(
            lang,
            "若授权窗口不可用，可在终端运行：",
            "If the authorization prompt is unavailable, run: ",
        ),
        helper_bin_display(status),
    )
}

/// Hover detail for `CoreMismatch`: shortened helper/host core hashes plus the
/// paths involved, so the mismatch can be diagnosed without digging in logs.
fn helper_mismatch_tooltip(status: &HelperStatus, helper: &str, host: &str, lang: Lang) -> String {
    let mut lines = vec![
        format!(
            "{}: {}",
            tr(lang, "特权服务内核", "Helper core"),
            short_hash(helper)
        ),
        format!(
            "{}: {}",
            tr(lang, "当前内核", "Host core"),
            short_hash(host)
        ),
    ];
    if let Some(core) = &status.host_core {
        lines.push(format!(
            "{}: {}",
            tr(lang, "当前内核路径", "Host core path"),
            core.display()
        ));
    }
    if !status.socket.as_os_str().is_empty() {
        lines.push(format!("socket: {}", status.socket.display()));
    }
    lines.join("\n")
}

/// Map the live helper status to the card's view model.
pub(crate) fn helper_row_model(status: &HelperStatus, lang: Lang) -> HelperRowModel {
    let bin_missing = status.helper_bin.is_none();
    let last_error = status
        .last_error
        .as_deref()
        .and_then(normalize_detail)
        .map(|err| format!("{}{}", tr(lang, "最近错误：", "Last error: "), err));
    let install_visible = !matches!(status.state, HelperState::Running);
    let install_label =
        install_visible.then(|| helper_install_label(&status.state, lang).to_string());
    let install_icon = install_visible.then(|| {
        if matches!(status.state, HelperState::NotInstalled) {
            ph::SHIELD_PLUS
        } else {
            ph::ARROWS_CLOCKWISE
        }
    });
    let missing_bin_hint = if bin_missing && install_visible {
        Some(
            tr(
                lang,
                "未找到 flclash-rs-helper 可执行文件，请确认已安装发布包",
                "flclash-rs-helper was not found; make sure the release package is installed",
            )
            .to_string(),
        )
    } else {
        None
    };
    let mut model = HelperRowModel {
        tone: HelperTone::Muted,
        icon: ph::SHIELD_WARNING,
        title: String::new(),
        hint: String::new(),
        detail: None,
        tooltip: None,
        install_label,
        install_icon,
        install_enabled: install_visible && !bin_missing,
        uninstall_visible: status.installed || status.socket_present,
        uninstall_enabled: !bin_missing,
        missing_bin_hint,
        manual_hint: helper_manual_hint(status, lang),
    };

    match &status.state {
        HelperState::Running => {
            model.tone = HelperTone::Success;
            model.icon = ph::SHIELD_CHECK;
            model.title = tr(
                lang,
                "已启用 · 内核由特权服务以 root 权限启动",
                "Enabled · core runs as root via the helper",
            )
            .to_string();
            model.hint = tr(
                lang,
                "TUN 可用；无需以 root 身份启动整个应用",
                "TUN is available; no need to run the whole app as root",
            )
            .to_string();
            // Version line when the helper answered `ping`; fall back to the
            // last error if one was recorded.
            model.detail = status
                .helper_version
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(|v| format!("{}{}", tr(lang, "特权服务版本 ", "Helper version "), v))
                .or(last_error);
        }
        HelperState::InstalledNotRunning => {
            model.tone = HelperTone::Warning;
            model.icon = ph::SHIELD;
            model.title = tr(lang, "已安装但未运行", "Installed, not running").to_string();
            model.hint = tr(
                lang,
                "系统服务未运行，可尝试重新安装或执行 sudo systemctl start flclash-rs-helper",
                "The service is not running; try reinstalling or run `sudo systemctl start flclash-rs-helper`",
            )
            .to_string();
            model.detail = last_error;
        }
        HelperState::CoreMismatch { helper, host } => {
            model.tone = HelperTone::Warning;
            model.icon = ph::SHIELD_WARNING;
            model.title = tr(lang, "版本不匹配", "Version mismatch").to_string();
            model.hint = tr(
                lang,
                "已安装的特权服务与当前内核不一致，请重新安装",
                "The installed helper does not match this core; reinstall it",
            )
            .to_string();
            model.tooltip = Some(helper_mismatch_tooltip(status, helper, host, lang));
            model.detail = last_error;
        }
        HelperState::NotInstalled => {
            model.tone = HelperTone::Muted;
            model.icon = ph::SHIELD_WARNING;
            model.title = tr(lang, "未安装", "Not installed").to_string();
            model.hint = tr(
                lang,
                "安装后 TUN 可作为普通用户使用",
                "Install it to use TUN as a regular user",
            )
            .to_string();
            model.detail = last_error;
        }
    }
    model
}

/// Small muted line with a leading icon, used for hints inside the helper card.
fn small_note(ui: &mut Ui, p: &Palette, icon: &str, icon_color: egui::Color32, text: &str) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.label(RichText::new(icon).size(13.0).color(icon_color));
        ui.add(egui::Label::new(RichText::new(text).size(12.0).color(p.on_surface_variant)).wrap());
    });
}

/// "Privileged helper" card: status block + install/uninstall actions + a
/// terminal fallback hint. Sits at the top of the TUN page so a normal user
/// can enable TUN without running the whole app as root.
fn helper_card(ui: &mut Ui, sx: &mut SectionCtx) {
    let lang = sx.lang;
    let p = sx.p;
    let busy = sx.helper_busy;
    let model = helper_row_model(sx.helper, lang);
    let tone = match model.tone {
        HelperTone::Success => p.success,
        HelperTone::Warning => p.warning,
        HelperTone::Muted => p.on_surface_variant,
    };
    let mut install_clicked = false;
    let mut uninstall_clicked = false;

    components::card(ui, |ui| {
        components::section_title(ui, tr(lang, "特权服务", "Privileged helper"));
        ui.add(
            egui::Label::new(
                RichText::new(tr(
                    lang,
                    "安装后由系统服务以 root 权限启动内核，TUN 可正常工作；安装时会请求管理员授权（pkexec/sudo）。",
                    "Once installed, a system service starts the core as root so TUN works; installing asks for administrator authorization (pkexec/sudo).",
                ))
                .size(12.5)
                .color(p.on_surface_variant),
            )
            .wrap(),
        );
        ui.add_space(10.0);

        // Status block: light wash in the state's tone, icon + title + hint
        // (+ optional detail line). Muted for "not installed", amber for
        // attention states, green when the helper is serving the core.
        let block = egui::Frame::new()
            .fill(fade(tone, 0.08))
            .stroke(egui::Stroke::new(1.0, fade(tone, 0.28)))
            .corner_radius(12.0)
            .inner_margin(egui::Margin::symmetric(12, 10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    ui.vertical(|ui| {
                        ui.add_space(1.0);
                        ui.label(RichText::new(model.icon).size(18.0).color(tone));
                    });
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.add(
                            egui::Label::new(
                                RichText::new(&model.title)
                                    .size(13.5)
                                    .strong()
                                    .color(p.on_surface),
                            )
                            .wrap(),
                        );
                        ui.add(
                            egui::Label::new(
                                RichText::new(&model.hint)
                                    .size(12.5)
                                    .color(p.on_surface_variant),
                            )
                            .wrap(),
                        );
                        if let Some(detail) = &model.detail {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(detail)
                                        .size(11.5)
                                        .color(fade(p.on_surface_variant, 0.85)),
                                )
                                .wrap(),
                            );
                        }
                    });
                });
            });
        if let Some(tip) = &model.tooltip {
            block.response.on_hover_text(tip);
        }

        if let Some(hint) = &model.missing_bin_hint {
            ui.add_space(8.0);
            small_note(ui, p, ph::WARNING_CIRCLE, p.warning, hint);
        }

        ui.add_space(12.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if let (Some(label), Some(icon)) = (&model.install_label, model.install_icon) {
                let enabled = model.install_enabled && !busy;
                let resp = ui
                    .add_enabled_ui(enabled, |ui| {
                        components::tonal_button(ui, label, Some(icon))
                    })
                    .inner;
                if enabled && resp.clicked() {
                    install_clicked = true;
                }
            }
            if model.uninstall_visible {
                let enabled = model.uninstall_enabled && !busy;
                let resp = ui
                    .add_enabled_ui(enabled, |ui| {
                        components::outlined_button(
                            ui,
                            tr(lang, "卸载特权服务", "Uninstall helper"),
                            Some(ph::TRASH),
                        )
                    })
                    .inner;
                if enabled && resp.clicked() {
                    uninstall_clicked = true;
                }
            }
            if busy {
                ui.add_space(4.0);
                components::spinner(ui);
                ui.label(
                    RichText::new(tr(
                        lang,
                        "正在请求管理员授权…",
                        "Waiting for administrator authorization…",
                    ))
                    .size(12.5)
                    .color(p.on_surface_variant),
                );
            }
        });

        ui.add_space(8.0);
        footnote(ui, p, ph::TERMINAL_WINDOW, &model.manual_hint);
    });

    if install_clicked {
        sx.actions.push(AppAction::InstallHelper);
    }
    if uninstall_clicked {
        sx.actions.push(AppAction::UninstallHelper);
    }
}

pub(super) fn ui(ui: &mut Ui, sx: &mut SectionCtx) {
    let lang = sx.lang;
    let p = sx.p;

    // ---- Privileged helper service ---------------------------------------
    helper_card(ui, sx);
    ui.add_space(CARD_GAP);

    // ---- Privilege / restart warning -------------------------------------
    notice(
        ui,
        p,
        Tone::Warning,
        ph::WARNING,
        tr(
            lang,
            "TUN 会创建虚拟网卡接管系统流量，需要 root 或 CAP_NET_ADMIN 权限。运行中修改 TUN 设置会触发配置重新应用，可能造成短暂断流；若内核未以特权启动，启用后可能无法生效。",
            "TUN creates a virtual adapter and takes over system traffic; it requires root or CAP_NET_ADMIN privileges. Changing TUN settings while the core is running re-applies the configuration and may briefly interrupt connections; if the core was not started privileged, TUN may not take effect.",
        ),
    );
    ui.add_space(10.0);
    privilege_row(ui, p, lang, sx.helper);
    ui.add_space(CARD_GAP);

    // ---- Virtual adapter --------------------------------------------------
    components::card(ui, |ui| {
        components::section_title(ui, tr(lang, "虚拟网卡", "Virtual adapter"));

        toggle(
            ui,
            sx,
            tr(lang, "启用 TUN", "Enable TUN"),
            tr(
                lang,
                "创建虚拟网卡并以网络层接管系统流量（需特权）",
                "Create a virtual adapter and take over system traffic at the network layer (needs privileges)",
            ),
            |s| s.tun_enable,
            |s, v| s.tun_enable = v,
            true,
        );
        hairline(ui, p);

        components::setting_row(
            ui,
            tr(lang, "协议栈", "Stack"),
            Some(tr(
                lang,
                "System 使用系统协议栈（性能最佳）；GVisor 更隔离；Mixed 兼顾两者",
                "System uses the OS stack (fastest); GVisor is more isolated; Mixed balances both",
            )),
            |ui| {
                let cur = sx.settings.tun_stack;
                let opts = [
                    (TunStack::System, tr(lang, "System", "System")),
                    (TunStack::Gvisor, tr(lang, "GVisor", "GVisor")),
                    (TunStack::Mixed, tr(lang, "Mixed", "Mixed")),
                ];
                segmented_field(
                    ui,
                    sx,
                    "tun_stack",
                    &opts,
                    cur,
                    |s, v| s.tun_stack = v,
                    true,
                );
            },
        );
        hairline(ui, p);

        toggle(
            ui,
            sx,
            tr(lang, "自动路由", "Auto route"),
            tr(
                lang,
                "自动添加路由规则，让系统流量进入 TUN 网卡",
                "Add routing rules automatically so system traffic enters the TUN adapter",
            ),
            |s| s.tun_auto_route,
            |s, v| s.tun_auto_route = v,
            true,
        );
        hairline(ui, p);

        toggle(
            ui,
            sx,
            tr(lang, "自动检测接口", "Auto detect interface"),
            tr(
                lang,
                "自动识别默认出口网卡，避免流量回环",
                "Detect the default outbound interface automatically to avoid traffic loops",
            ),
            |s| s.tun_auto_detect_interface,
            |s, v| s.tun_auto_detect_interface = v,
            true,
        );
        hairline(ui, p);

        toggle(
            ui,
            sx,
            tr(lang, "严格路由", "Strict route"),
            tr(
                lang,
                "强制所有连接经过 TUN，阻止绕过代理的直连流量",
                "Force every connection through TUN and block direct traffic that would bypass the proxy",
            ),
            |s| s.tun_strict_route,
            |s, v| s.tun_strict_route = v,
            true,
        );
        hairline(ui, p);

        toggle(
            ui,
            sx,
            tr(lang, "DNS 劫持", "DNS hijack"),
            tr(
                lang,
                "劫持经过 TUN 的 DNS 请求，交由内核 DNS 处理",
                "Hijack DNS requests passing through TUN and hand them to the core's DNS",
            ),
            |s| s.tun_dns_hijack,
            |s, v| s.tun_dns_hijack = v,
            true,
        );
        hairline(ui, p);

        text_row(
            ui,
            sx,
            Field::TunMtu,
            tr(lang, "MTU", "MTU"),
            tr(
                lang,
                "虚拟网卡的最大传输单元，常用 1500 或 9000；留空恢复默认",
                "Maximum transmission unit of the virtual adapter; typically 1500 or 9000. Leave empty for the default",
            ),
            "9000",
            None,
            110.0,
        );
    });
    ui.add_space(CARD_GAP);

    // ---- DNS override -----------------------------------------------------
    components::card(ui, |ui| {
        components::section_title(ui, tr(lang, "DNS 覆盖", "DNS override"));

        toggle(
            ui,
            sx,
            tr(lang, "覆盖订阅 DNS", "Override profile DNS"),
            tr(
                lang,
                "用内置 DNS 配置覆盖订阅 DNS",
                "Replace the profile's DNS settings with the built-in DNS configuration",
            ),
            |s| s.dns_override,
            |s, v| s.dns_override = v,
            true,
        );

        ui.add_space(10.0);
        components::block(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.label(
                    egui::RichText::new(ph::GLOBE_SIMPLE)
                        .size(15.0)
                        .color(p.primary),
                );
                ui.label(
                    egui::RichText::new(tr(
                        lang,
                        "启用后将应用以下内置配置",
                        "The following built-in settings apply when enabled",
                    ))
                    .size(13.0)
                    .strong()
                    .color(p.on_surface),
                );
            });
            ui.add_space(8.0);
            preview_point(
                ui,
                p.primary,
                tr(
                    lang,
                    "覆盖订阅中的 dns 配置段，使用客户端内置的 DNS 方案",
                    "Replaces the profile's `dns` section with the client's built-in DNS plan",
                ),
            );
            ui.add_space(5.0);
            preview_point(
                ui,
                p.primary,
                tr(
                    lang,
                    "保留订阅的代理节点与分流规则，不改变出口选择",
                    "Keeps the profile's proxy nodes and routing rules; outbound selection is untouched",
                ),
            );
            ui.add_space(5.0);
            preview_point(
                ui,
                p.primary,
                tr(
                    lang,
                    "DNS 查询由内核本地解析并缓存，减少泄漏与额外延迟",
                    "DNS lookups are resolved and cached locally by the core to reduce leaks and extra latency",
                ),
            );
            ui.add_space(5.0);
            preview_point(
                ui,
                fade(p.on_surface_variant, 0.9),
                tr(
                    lang,
                    "关闭后恢复使用订阅自带 DNS；修改即时生效",
                    "Turning it off restores the profile's own DNS; changes apply immediately",
                ),
            );
        });

        ui.add_space(8.0);
        footnote(
            ui,
            p,
            ph::INFO,
            tr(
                lang,
                "DNS 覆盖与 TUN 配合使用效果最佳；未启用 TUN 时仅影响内核自身的 DNS 解析。",
                "DNS override works best together with TUN; without TUN it only affects the core's own resolution.",
            ),
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn helper(state: HelperState) -> HelperStatus {
        HelperStatus {
            state,
            socket: PathBuf::from("/run/flclash-rs/helper.sock"),
            unit: PathBuf::from("/etc/systemd/system/flclash-rs-helper.service"),
            installed: true,
            socket_present: true,
            helper_bin: Some(PathBuf::from("/usr/bin/flclash-rs-helper")),
            host_core: None,
            host_core_sha256: None,
            helper_core_sha256: None,
            helper_version: None,
            last_error: None,
        }
    }

    fn not_installed() -> HelperStatus {
        HelperStatus {
            installed: false,
            socket_present: false,
            ..helper(HelperState::NotInstalled)
        }
    }

    fn priv_status(euid: u32, has_net_admin: bool, level: PrivilegeLevel) -> PrivilegeStatus {
        PrivilegeStatus {
            euid,
            has_net_admin,
            level,
        }
    }

    fn unprivileged() -> PrivilegeStatus {
        priv_status(1000, false, PrivilegeLevel::Unprivileged)
    }

    // ---- Privileged helper card model -------------------------------------

    #[test]
    fn helper_running_state_zh_and_en() {
        let mut status = helper(HelperState::Running);
        status.helper_version = Some("0.1.0".to_string());
        status.socket_present = true;

        let zh = helper_row_model(&status, Lang::Zh);
        assert_eq!(zh.tone, HelperTone::Success);
        assert_eq!(zh.icon, ph::SHIELD_CHECK);
        assert_eq!(zh.title, "已启用 · 内核由特权服务以 root 权限启动");
        assert_eq!(zh.hint, "TUN 可用；无需以 root 身份启动整个应用");
        assert_eq!(zh.detail.as_deref(), Some("特权服务版本 0.1.0"));
        // Running: no install button, uninstall is offered.
        assert_eq!(zh.install_label, None);
        assert_eq!(zh.install_icon, None);
        assert!(!zh.install_enabled);
        assert!(zh.uninstall_visible);
        assert!(zh.uninstall_enabled);
        assert_eq!(zh.missing_bin_hint, None);
        assert_eq!(zh.tooltip, None);
        assert_eq!(
            zh.manual_hint,
            "若授权窗口不可用，可在终端运行：sudo /usr/bin/flclash-rs-helper install"
        );

        let en = helper_row_model(&status, Lang::En);
        assert_eq!(en.tone, HelperTone::Success);
        assert_eq!(en.icon, ph::SHIELD_CHECK);
        assert_eq!(en.title, "Enabled · core runs as root via the helper");
        assert_eq!(
            en.hint,
            "TUN is available; no need to run the whole app as root"
        );
        assert_eq!(en.detail.as_deref(), Some("Helper version 0.1.0"));
        assert_eq!(en.install_label, None);
        assert!(!en.install_enabled);
        assert_eq!(
            en.manual_hint,
            "If the authorization prompt is unavailable, run: sudo /usr/bin/flclash-rs-helper install"
        );
    }

    #[test]
    fn helper_installed_not_running_state_zh_and_en() {
        let mut status = helper(HelperState::InstalledNotRunning);
        status.socket_present = false;
        status.last_error = Some("helper socket is missing (service not running)".to_string());

        let zh = helper_row_model(&status, Lang::Zh);
        assert_eq!(zh.tone, HelperTone::Warning);
        assert_eq!(zh.icon, ph::SHIELD);
        assert_eq!(zh.title, "已安装但未运行");
        assert_eq!(
            zh.hint,
            "系统服务未运行，可尝试重新安装或执行 sudo systemctl start flclash-rs-helper"
        );
        assert_eq!(
            zh.detail.as_deref(),
            Some("最近错误：helper socket is missing (service not running)")
        );
        assert_eq!(zh.install_label.as_deref(), Some("重新安装"));
        assert_eq!(zh.install_icon, Some(ph::ARROWS_CLOCKWISE));
        assert!(zh.install_enabled);
        assert!(zh.uninstall_visible);
        assert!(zh.uninstall_enabled);
        assert_eq!(zh.missing_bin_hint, None);

        let en = helper_row_model(&status, Lang::En);
        assert_eq!(en.tone, HelperTone::Warning);
        assert_eq!(en.icon, ph::SHIELD);
        assert_eq!(en.title, "Installed, not running");
        assert_eq!(
            en.hint,
            "The service is not running; try reinstalling or run `sudo systemctl start flclash-rs-helper`"
        );
        assert_eq!(
            en.detail.as_deref(),
            Some("Last error: helper socket is missing (service not running)")
        );
        assert_eq!(en.install_label.as_deref(), Some("Reinstall"));
        assert!(en.install_enabled);
    }

    #[test]
    fn helper_core_mismatch_state_zh_and_en() {
        let mut status = helper(HelperState::CoreMismatch {
            helper: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
            host: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string(),
        });
        status.socket_present = false;
        status.host_core = Some(PathBuf::from("/opt/flclash/core"));
        status.host_core_sha256 = Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string());
        status.helper_core_sha256 = Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string());

        let zh = helper_row_model(&status, Lang::Zh);
        assert_eq!(zh.tone, HelperTone::Warning);
        assert_eq!(zh.icon, ph::SHIELD_WARNING);
        assert_eq!(zh.title, "版本不匹配");
        assert_eq!(zh.hint, "已安装的特权服务与当前内核不一致，请重新安装");
        assert_eq!(zh.install_label.as_deref(), Some("重新安装"));
        assert_eq!(zh.install_icon, Some(ph::ARROWS_CLOCKWISE));
        assert!(zh.install_enabled);
        assert!(zh.uninstall_visible);
        assert_eq!(zh.detail, None);
        let tip = zh.tooltip.expect("mismatch exposes hash tooltip");
        assert!(tip.contains("特权服务内核: aaaaaaaaaaaa…"), "{tip}");
        assert!(tip.contains("当前内核: bbbbbbbbbbbb…"), "{tip}");
        assert!(tip.contains("当前内核路径: /opt/flclash/core"), "{tip}");
        assert!(tip.contains("socket: /run/flclash-rs/helper.sock"), "{tip}");

        let en = helper_row_model(&status, Lang::En);
        assert_eq!(en.tone, HelperTone::Warning);
        assert_eq!(en.icon, ph::SHIELD_WARNING);
        assert_eq!(en.title, "Version mismatch");
        assert_eq!(
            en.hint,
            "The installed helper does not match this core; reinstall it"
        );
        assert_eq!(en.install_label.as_deref(), Some("Reinstall"));
        let tip = en.tooltip.expect("mismatch exposes hash tooltip");
        assert!(tip.contains("Helper core: aaaaaaaaaaaa…"), "{tip}");
        assert!(tip.contains("Host core: bbbbbbbbbbbb…"), "{tip}");
        assert!(tip.contains("Host core path: /opt/flclash/core"), "{tip}");
    }

    #[test]
    fn helper_not_installed_state_zh_and_en() {
        let status = not_installed();

        let zh = helper_row_model(&status, Lang::Zh);
        assert_eq!(zh.tone, HelperTone::Muted);
        assert_eq!(zh.icon, ph::SHIELD_WARNING);
        assert_eq!(zh.title, "未安装");
        assert_eq!(zh.hint, "安装后 TUN 可作为普通用户使用");
        assert_eq!(zh.install_label.as_deref(), Some("安装特权服务"));
        assert_eq!(zh.install_icon, Some(ph::SHIELD_PLUS));
        assert!(zh.install_enabled);
        // Nothing installed and no socket: no uninstall action.
        assert!(!zh.uninstall_visible);
        assert!(zh.uninstall_enabled);
        assert_eq!(zh.missing_bin_hint, None);
        assert_eq!(zh.detail, None);

        let en = helper_row_model(&status, Lang::En);
        assert_eq!(en.tone, HelperTone::Muted);
        assert_eq!(en.icon, ph::SHIELD_WARNING);
        assert_eq!(en.title, "Not installed");
        assert_eq!(en.hint, "Install it to use TUN as a regular user");
        assert_eq!(en.install_label.as_deref(), Some("Install helper"));
        assert_eq!(en.install_icon, Some(ph::SHIELD_PLUS));
        assert!(en.install_enabled);
        assert!(!en.uninstall_visible);
    }

    #[test]
    fn helper_missing_binary_disables_install_and_hints() {
        let mut status = not_installed();
        status.helper_bin = None;

        let zh = helper_row_model(&status, Lang::Zh);
        assert_eq!(zh.install_label.as_deref(), Some("安装特权服务"));
        assert!(!zh.install_enabled);
        assert_eq!(
            zh.missing_bin_hint.as_deref(),
            Some("未找到 flclash-rs-helper 可执行文件，请确认已安装发布包")
        );
        // The terminal fallback cannot name an absolute path that is missing.
        assert_eq!(
            zh.manual_hint,
            "若授权窗口不可用，可在终端运行：sudo flclash-rs-helper install"
        );

        let en = helper_row_model(&status, Lang::En);
        assert!(!en.install_enabled);
        assert_eq!(
            en.missing_bin_hint.as_deref(),
            Some("flclash-rs-helper was not found; make sure the release package is installed")
        );
        assert_eq!(
            en.manual_hint,
            "If the authorization prompt is unavailable, run: sudo flclash-rs-helper install"
        );
    }

    #[test]
    fn helper_missing_binary_while_running_keeps_status_and_disables_uninstall() {
        // A running helper without a local binary is still usable; only the
        // uninstall action is disabled, and no "missing binary" callout shows.
        let mut status = helper(HelperState::Running);
        status.helper_bin = None;

        let zh = helper_row_model(&status, Lang::Zh);
        assert_eq!(zh.tone, HelperTone::Success);
        assert_eq!(zh.install_label, None);
        assert!(!zh.install_enabled);
        assert!(zh.uninstall_visible);
        assert!(!zh.uninstall_enabled);
        assert_eq!(zh.missing_bin_hint, None);
        assert_eq!(
            zh.manual_hint,
            "若授权窗口不可用，可在终端运行：sudo flclash-rs-helper install"
        );
    }

    #[test]
    fn helper_last_error_is_normalized_into_one_line() {
        let mut status = helper(HelperState::InstalledNotRunning);
        status.last_error = Some("  line one\n   line\ttwo  ".to_string());

        let zh = helper_row_model(&status, Lang::Zh);
        assert_eq!(zh.detail.as_deref(), Some("最近错误：line one line two"));

        // Whitespace-only errors are dropped rather than rendered as an empty
        // "Last error:" label.
        status.last_error = Some("   \n ".to_string());
        let en = helper_row_model(&status, Lang::En);
        assert_eq!(en.detail, None);
    }

    #[test]
    fn helper_running_prefers_version_over_last_error() {
        let mut status = helper(HelperState::Running);
        status.helper_version = Some(" 2.0.0 ".to_string());
        status.last_error = Some("stale ping error".to_string());

        let zh = helper_row_model(&status, Lang::Zh);
        assert_eq!(zh.detail.as_deref(), Some("特权服务版本 2.0.0"));

        status.helper_version = Some("   ".to_string());
        let en = helper_row_model(&status, Lang::En);
        assert_eq!(en.detail.as_deref(), Some("Last error: stale ping error"));
    }

    #[test]
    fn helper_uninstall_visibility_follows_installed_or_socket() {
        // Socket left behind after a partial uninstall: still offer uninstall.
        let mut status = not_installed();
        status.socket_present = true;
        let zh = helper_row_model(&status, Lang::Zh);
        assert!(zh.uninstall_visible);
        assert!(zh.uninstall_enabled);

        // Installed unit but no socket: offer uninstall too.
        let mut status = helper(HelperState::InstalledNotRunning);
        status.socket_present = false;
        let en = helper_row_model(&status, Lang::En);
        assert!(en.uninstall_visible);
        assert!(en.uninstall_enabled);
    }

    #[test]
    fn short_hash_shortens_to_twelve_chars() {
        assert_eq!(short_hash(""), "—");
        assert_eq!(short_hash("   "), "—");
        assert_eq!(short_hash("abc"), "abc");
        assert_eq!(short_hash("0123456789ab"), "0123456789ab");
        assert_eq!(short_hash("0123456789abcdef"), "0123456789ab…");
        assert_eq!(short_hash(" 0123456789abcdef "), "0123456789ab…");
    }

    // ---- Privilege row model ----------------------------------------------

    #[test]
    fn privilege_row_unprivileged_without_helper_keeps_warning_strip() {
        let status = unprivileged();

        let zh = privilege_model(&status, &not_installed(), Lang::Zh);
        assert_eq!(zh.kind, PrivilegeRowKind::Unprivileged);
        assert_eq!(zh.line, None);
        assert_eq!(zh.title.as_deref(), Some("当前权限：普通用户"));
        assert_eq!(
            zh.hint.as_deref(),
            Some("TUN 需要 root 或 CAP_NET_ADMIN；以 sudo 启动，或关闭 TUN 使用代理端口")
        );
        assert_eq!(zh.tooltip, "euid = 1000 · CAP_NET_ADMIN：未授予");

        let en = privilege_model(&status, &not_installed(), Lang::En);
        assert_eq!(en.kind, PrivilegeRowKind::Unprivileged);
        assert_eq!(en.line, None);
        assert_eq!(
            en.title.as_deref(),
            Some("Current privileges: standard user")
        );
        assert_eq!(
            en.hint.as_deref(),
            Some(
                "TUN needs root or CAP_NET_ADMIN; start with sudo or keep TUN off and use the mixed port"
            )
        );
        assert_eq!(en.tooltip, "euid = 1000 · CAP_NET_ADMIN: not granted");
    }

    #[test]
    fn privilege_row_unprivileged_with_running_helper_shows_success_line() {
        let mut running = helper(HelperState::Running);
        running.socket_present = true;

        let zh = privilege_model(&unprivileged(), &running, Lang::Zh);
        assert_eq!(zh.kind, PrivilegeRowKind::Helper);
        assert_eq!(
            zh.line.as_deref(),
            Some("当前权限：普通用户 · 通过特权服务运行内核，TUN 可用")
        );
        assert_eq!(zh.title, None);
        assert_eq!(zh.hint, None);
        assert_eq!(zh.tooltip, "euid = 1000 · CAP_NET_ADMIN：未授予");

        let en = privilege_model(&unprivileged(), &running, Lang::En);
        assert_eq!(en.kind, PrivilegeRowKind::Helper);
        assert_eq!(
            en.line.as_deref(),
            Some(
                "Current privileges: standard user · core runs via the privileged helper, TUN available"
            )
        );
        assert_eq!(en.title, None);
    }

    #[test]
    fn privilege_row_unprivileged_with_stopped_helper_keeps_warning_strip() {
        // Installed or mismatched helpers are not usable: the warning strip
        // stays (the card above explains how to fix the helper).
        for state in [
            HelperState::InstalledNotRunning,
            HelperState::CoreMismatch {
                helper: "aaaa".to_string(),
                host: "bbbb".to_string(),
            },
        ] {
            let mut status = helper(state);
            status.socket_present = false;
            let model = privilege_model(&unprivileged(), &status, Lang::Zh);
            assert_eq!(model.kind, PrivilegeRowKind::Unprivileged);
            assert_eq!(model.line, None);
            assert_eq!(model.title.as_deref(), Some("当前权限：普通用户"));
        }
    }

    #[test]
    fn privilege_row_root_and_cap_take_precedence() {
        let root = priv_status(0, true, PrivilegeLevel::Root);
        let zh = privilege_model(&root, &not_installed(), Lang::Zh);
        assert_eq!(zh.kind, PrivilegeRowKind::Root);
        assert_eq!(zh.line.as_deref(), Some("当前权限：root · 可配置 TUN"));
        assert_eq!(zh.title, None);
        assert_eq!(zh.hint, None);
        assert_eq!(zh.tooltip, "euid = 0 · CAP_NET_ADMIN：已授予");

        // A running helper must not change the root line into the helper line.
        let running = helper(HelperState::Running);
        let zh = privilege_model(&root, &running, Lang::Zh);
        assert_eq!(zh.kind, PrivilegeRowKind::Root);
        assert_eq!(zh.line.as_deref(), Some("当前权限：root · 可配置 TUN"));

        let cap = priv_status(0, true, PrivilegeLevel::CapNetAdmin);
        let zh = privilege_model(&cap, &not_installed(), Lang::Zh);
        assert_eq!(zh.kind, PrivilegeRowKind::Root);
        assert_eq!(
            zh.line.as_deref(),
            Some("当前权限：CAP_NET_ADMIN · 可配置 TUN")
        );

        let en = privilege_model(&cap, &not_installed(), Lang::En);
        assert_eq!(
            en.line.as_deref(),
            Some("Current privileges: CAP_NET_ADMIN · TUN configurable")
        );
        assert_eq!(en.tooltip, "euid = 0 · CAP_NET_ADMIN: granted");
    }
}
