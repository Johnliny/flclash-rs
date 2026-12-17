//! About page — owner: ui-pages-3 (G).
//!
//! 居中 hero 布局：应用标识、名称与版本、简介、内核信息、相关链接、许可与功能范围说明。
//! 应用图标来自 `assets/images/icon.png`，首次进入时解码为 256² 纹理并缓存于页面状态。

use eframe::egui::epaint::Shadow;
use eframe::egui::{
    self, Align, Align2, Color32, FontId, Label, Layout, RichText, ScrollArea, Sense, Stroke, Ui,
    Vec2,
};
use egui_phosphor::regular as ph;
use flclash_core::model::Lang;

use crate::app::{AppAction, PageCtx};
use crate::components::{self, BadgeTone};
use crate::i18n::tr;
use crate::theme::Palette;

/// 卡片之间的垂直间距（与设置页保持一致）。
const CARD_GAP: f32 = 16.0;
/// 居中内容列的最小/最大宽度：窗口较窄时保留两侧留白，较宽时避免行宽过大影响可读性。
const CONTENT_MIN: f32 = 300.0;
const CONTENT_MAX: f32 = 720.0;

const REPO_FLCLASH: &str = "https://github.com/concord-net/FlClash";
const REPO_CONCORD: &str = "https://github.com/concord-net/concord";
const REPO_PRISM: &str = "https://github.com/chen08209/prism_ui";
const REPO_ISSUES: &str = "https://github.com/concord-net/FlClash/issues";
const GPL_URL: &str = "https://www.gnu.org/licenses/gpl-3.0.html";
/// Shorter display forms for the link rows (the full URLs go to `OpenUrl`).
const SHOW_FLCLASH: &str = "github.com/concord-net/FlClash";
const SHOW_CONCORD: &str = "github.com/concord-net/concord";
const SHOW_PRISM: &str = "github.com/chen08209/prism_ui";
const SHOW_ISSUES: &str = "github.com/concord-net/FlClash/issues";

#[derive(Default)]
pub struct State {
    /// 已解码的应用图标纹理；加载成功后长期缓存。
    icon: Option<egui::TextureHandle>,
    /// 图标文件缺失或解码失败时置位，避免每帧重试。
    icon_failed: bool,
}

pub fn ui(ui: &mut Ui, cx: &mut PageCtx, state: &mut State) {
    let lang = cx.lang;
    ensure_icon(ui, cx, state);
    let icon_tex = state.icon.clone();

    let th = cx.theme;
    let p = &th.palette;
    let dark = cx.dark;
    let snap = cx.snapshot.clone();
    let actions = &mut *cx.actions;

    ScrollArea::vertical()
        .id_salt("about_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.add_space(4.0);
            ui.vertical_centered(|ui| {
                // ---- Hero：图标、名称、版本与标语 ----
                if let Some(tex) = icon_tex.as_ref() {
                    hero_icon(ui, p, dark, tex);
                } else {
                    hero_monogram(ui, p);
                }
                ui.add_space(18.0);
                centered_col(ui, |ui| {
                    ui.label(RichText::new("FlClash RS").size(28.0).strong().color(p.on_surface));
                    ui.add_space(10.0);
                    pill(
                        ui,
                        &format!("v{}", env!("CARGO_PKG_VERSION")),
                        p.primary_container,
                        p.on_primary_container,
                    );
                    ui.add_space(13.0);
                    ui.add(
                        Label::new(
                            RichText::new(tr(
                                lang,
                                "FlClash 的 Rust 重写版 · 原生 egui 桌面客户端",
                                "A Rust rewrite of FlClash — a native egui desktop client",
                            ))
                            .size(14.0)
                            .color(p.on_surface_variant),
                        )
                        .wrap(),
                    );
                    ui.add_space(5.0);
                    ui.add(
                        Label::new(
                            RichText::new(tr(
                                lang,
                                "以 Rust 重新实现桌面端，保留 FlClash 的界面与交互习惯，并复用 Concord 内核完成代理、分流与延迟测试。",
                                "The desktop client reimplemented in Rust, keeping FlClash's look and feel and reusing the Concord core for proxying, routing and latency tests.",
                            ))
                            .size(12.5)
                            .color(p.outline),
                        )
                        .wrap(),
                    );
                });
                ui.add_space(22.0);

                // ---- 简介 + 三个亮点 ----
                centered_card(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.add(
                        Label::new(
                            RichText::new(tr(
                                lang,
                                "FlClash RS 是 FlClash 的桌面重写版：使用 Rust 与 egui 构建，将原本基于 Flutter 的界面替换为原生渲染的桌面客户端，同时通过 IPC 复用 Concord 内核，继续使用熟悉的订阅、规则与代理体验。",
                                "FlClash RS is a desktop rewrite of FlClash: built with Rust and egui, it replaces the Flutter interface with a natively rendered desktop client while reusing the Concord core over IPC, so the familiar profiles, rules and proxying keep working.",
                            ))
                            .size(13.5)
                            .color(p.on_surface),
                        )
                        .wrap(),
                    );
                    ui.add_space(16.0);
                    // 注意：外壳把内容区的 `item_spacing` 设为 (0, 0)，而 `ui.columns` 的列间距
                    // 直接取自它；这里显式恢复列间距，避免相邻列的文字首尾相接。
                    ui.scope(|ui| {
                        ui.spacing_mut().item_spacing.x = 18.0;
                        ui.columns(3, |cols| {
                        highlight(
                            &mut cols[0],
                            p,
                            ph::LIGHTNING,
                            tr(lang, "原生界面", "Native UI"),
                            tr(
                                lang,
                                "Rust + egui 直接渲染，启动轻快、资源占用更低。",
                                "Rendered directly with Rust + egui — quick to start and lighter on resources.",
                            ),
                        );
                        highlight(
                            &mut cols[1],
                            p,
                            ph::PLUGS_CONNECTED,
                            tr(lang, "Concord 内核", "Concord core"),
                            tr(
                                lang,
                                "通过 IPC 复用成熟的代理内核，规则与协议行为与 FlClash 一致。",
                                "Reuses the mature proxy core over IPC — same rule and protocol behaviour as FlClash.",
                            ),
                        );
                        highlight(
                            &mut cols[2],
                            p,
                            ph::STACK,
                            tr(lang, "兼容 FlClash", "FlClash compatible"),
                            tr(
                                lang,
                                "沿用 FlClash 的配置目录、订阅与设置结构，可平滑迁移。",
                                "Keeps FlClash's config directories, profiles and settings for a smooth migration.",
                            ),
                        );
                        });
                    });
                });

                // ---- 内核信息 ----
                centered_card(ui, |ui| {
                    ui.set_width(ui.available_width());
                    components::section_title(ui, tr(lang, "内核信息", "Core information"));
                    match snap.core.as_ref() {
                        Some(core) => {
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                components::badge(ui, tr(lang, "已连接", "Connected"), BadgeTone::Success);
                                ui.label(
                                    RichText::new(tr(lang, "Concord 内核正在运行", "The Concord core is running"))
                                        .size(12.5)
                                        .color(p.on_surface_variant),
                                );
                            });
                            let protocol = core.protocol.to_string();
                            info_rows(
                                ui,
                                p,
                                &[
                                    (tr(lang, "内核版本", "Core version"), core.version.as_str()),
                                    (tr(lang, "运行平台", "Platform"), core.platform.as_str()),
                                    (tr(lang, "内核引擎", "Engine"), core.engine.as_str()),
                                    (tr(lang, "协议版本", "Protocol"), protocol.as_str()),
                                ],
                            );
                        }
                        None => {
                            ui.add_space(6.0);
                            let (tone, text) = if snap.core_running {
                                (BadgeTone::Warning, tr(lang, "启动中", "Starting"))
                            } else {
                                (BadgeTone::Neutral, tr(lang, "未连接", "Not connected"))
                            };
                            ui.horizontal(|ui| {
                                components::badge(ui, text, tone);
                                ui.label(
                                    RichText::new(if snap.core_running {
                                        tr(lang, "正在等待内核完成握手…", "Waiting for the core handshake…")
                                    } else {
                                        tr(
                                            lang,
                                            "内核尚未启动，启动后这里会显示版本与能力信息。",
                                            "The core is not running. Version and capability details appear here once it starts.",
                                        )
                                    })
                                    .size(12.5)
                                    .color(p.on_surface_variant),
                                );
                            });
                            ui.add_space(10.0);
                            components::block(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.add(
                                    Label::new(
                                        RichText::new(tr(
                                            lang,
                                            "可在「仪表盘」页面启动内核，或导入订阅并重新应用配置后再回来查看。",
                                            "Start the core from the Dashboard, or import a profile and apply it, then check back here.",
                                        ))
                                        .size(12.5)
                                        .color(p.on_surface_variant),
                                    )
                                    .wrap(),
                                );
                            });
                        }
                    }
                });

                // ---- 相关链接 ----
                centered_card(ui, |ui| {
                    ui.set_width(ui.available_width());
                    components::section_title(ui, tr(lang, "相关链接", "Links"));
                    ui.add_space(2.0);
                    link_row(
                        ui,
                        lang,
                        tr(lang, "FlClash 原项目", "FlClash project"),
                        SHOW_FLCLASH,
                        REPO_FLCLASH,
                        actions,
                    );
                    hairline(ui, p);
                    link_row(
                        ui,
                        lang,
                        tr(lang, "Concord 内核", "Concord core"),
                        SHOW_CONCORD,
                        REPO_CONCORD,
                        actions,
                    );
                    hairline(ui, p);
                    link_row(
                        ui,
                        lang,
                        tr(lang, "Prism UI 组件库", "Prism UI"),
                        SHOW_PRISM,
                        REPO_PRISM,
                        actions,
                    );
                    hairline(ui, p);
                    link_row(
                        ui,
                        lang,
                        tr(lang, "问题反馈", "Issue tracker"),
                        SHOW_ISSUES,
                        REPO_ISSUES,
                        actions,
                    );
                });

                // ---- 开源许可 ----
                centered_card(ui, |ui| {
                    ui.set_width(ui.available_width());
                    components::section_title(ui, tr(lang, "开源许可", "Open-source license"));
                    ui.add_space(2.0);
                    components::setting_row(
                        ui,
                        tr(lang, "GNU 通用公共许可证 v3.0", "GNU General Public License v3.0"),
                        Some(tr(
                            lang,
                            "本应用与随附源码的许可协议",
                            "License of this app and its bundled source",
                        )),
                        |ui| {
                            if components::outlined_button(
                                ui,
                                tr(lang, "查看许可", "View license"),
                                Some(ph::ARROW_SQUARE_OUT),
                            )
                            .clicked()
                            {
                                actions.push(AppAction::OpenUrl(GPL_URL.to_string()));
                            }
                        },
                    );
                    ui.add_space(10.0);
                    ui.add(
                        Label::new(
                            RichText::new(tr(
                                lang,
                                "你可以自由使用、修改与再分发本软件；衍生作品须以同一许可开源，且本软件不提供任何形式的担保。FlClash RS 与上游 FlClash、Concord 项目一样，均以 GPL-3.0 发布。",
                                "You may use, modify and redistribute this software freely; derivative works must stay under the same license, and the software comes with no warranty of any kind. Like upstream FlClash and Concord, FlClash RS is released under GPL-3.0.",
                            ))
                            .size(12.5)
                            .color(p.on_surface_variant),
                        )
                        .wrap(),
                    );
                    ui.add_space(10.0);
                    hairline(ui, p);
                    ui.add_space(10.0);
                    ui.add(
                        Label::new(
                            RichText::new(tr(
                                lang,
                                "感谢 FlClash、Concord 与 Prism UI 的作者和贡献者：本项目的界面语言与交互设计深受它们的启发。",
                                "Thanks to the authors and contributors of FlClash, Concord and Prism UI — this project's interface language and interaction design draw heavily on their work.",
                            ))
                            .size(12.5)
                            .color(p.on_surface_variant),
                        )
                        .wrap(),
                    );
                });

                // ---- 功能与限制 ----
                centered_card(ui, |ui| {
                    ui.set_width(ui.available_width());
                    components::section_title(ui, tr(lang, "功能与限制", "Features & limitations"));
                    ui.add_space(6.0);
                    ui.scope(|ui| {
                        ui.spacing_mut().item_spacing.x = 18.0;
                        ui.columns(2, |cols| {
                        list_col(
                            &mut cols[0],
                            p,
                            tr(lang, "已支持", "Supported"),
                            ph::CHECK_CIRCLE,
                            p.success,
                            &[
                                tr(lang, "导入 FlClash 的订阅与配置文件", "Import FlClash profiles and config files"),
                                tr(lang, "规则 / 全局 / 直连三种代理模式", "Rule / Global / Direct proxy modes"),
                                tr(lang, "TUN 模式与系统代理切换", "TUN mode and system proxy switching"),
                                tr(lang, "流量、请求与日志实时视图", "Live traffic, requests and logs"),
                                tr(lang, "沿用 FlClash 的设置与数据目录", "Reuses FlClash settings and data directories"),
                            ],
                        );
                        list_col(
                            &mut cols[1],
                            p,
                            tr(lang, "暂不支持", "Not yet supported"),
                            ph::X_CIRCLE,
                            p.warning,
                            &[
                                tr(lang, "覆写（Overrides）与脚本扩展", "Overrides and script extensions"),
                                tr(lang, "MITM 抓包与 Tailscale 集成", "MITM capture and Tailscale integration"),
                                tr(lang, "应用内自动更新", "In-app auto-update"),
                                tr(lang, "移动端平台（Android / iOS）", "Mobile platforms (Android / iOS)"),
                            ],
                        );
                        });
                    });
                    ui.add_space(12.0);
                    hairline(ui, p);
                    ui.add_space(10.0);
                    ui.add(
                        Label::new(
                            RichText::new(tr(
                                lang,
                                "TUN 模式与系统代理需要相应的系统权限；自动启动依赖桌面环境的自启动机制。若功能未生效，请检查权限设置或查看日志页。",
                                "TUN mode and the system proxy need the matching system privileges, and autostart relies on your desktop environment's startup mechanism. If something does not take effect, check permissions or the Logs page.",
                            ))
                            .size(12.0)
                            .color(p.outline),
                        )
                        .wrap(),
                    );
                });

                ui.add_space(4.0);
                ui.add(
                    Label::new(
                        RichText::new(tr(
                            lang,
                            "由 FlClash RS 贡献者用 Rust 构建 · 以 GPL-3.0 许可发布",
                            "Built with Rust by FlClash RS contributors · Licensed under GPL-3.0",
                        ))
                        .size(12.0)
                        .color(p.outline),
                    )
                    .wrap(),
                );
                ui.add_space(20.0);
            });
        });
}

// ---------------------------------------------------------------------------
// 图标加载
// ---------------------------------------------------------------------------

fn ensure_icon(ui: &Ui, cx: &PageCtx, state: &mut State) {
    if state.icon.is_some() || state.icon_failed {
        return;
    }
    let Some(path) = cx.paths.icon_png() else {
        state.icon_failed = true;
        return;
    };
    let Ok(img) = image::open(&path) else {
        state.icon_failed = true;
        return;
    };
    let rgba = img
        .resize(256, 256, image::imageops::FilterType::Lanczos3)
        .to_rgba8();
    let (w, h) = rgba.dimensions();
    let color_image =
        egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], rgba.as_raw());
    state.icon = Some(ui.ctx().load_texture(
        "about_app_icon",
        color_image,
        egui::TextureOptions::LINEAR,
    ));
}

// ---------------------------------------------------------------------------
// 布局辅助
// ---------------------------------------------------------------------------

/// 在 `vertical_centered` 内撑出固定宽度的居中内容列。
fn centered_col(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    let outer = ui.available_width();
    let content_w = (outer - 16.0).clamp(CONTENT_MIN, CONTENT_MAX);
    ui.allocate_ui_with_layout(
        Vec2::new(content_w, 0.0),
        Layout::top_down(Align::Center),
        |ui| {
            add(ui);
        },
    );
}

/// 居中的卡片：内容宽度限制在 [CONTENT_MIN, CONTENT_MAX]，窄窗口自动收缩。
fn centered_card(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    let outer = ui.available_width();
    let content_w = (outer - 16.0).clamp(CONTENT_MIN, CONTENT_MAX);
    ui.allocate_ui_with_layout(
        Vec2::new(content_w, 0.0),
        Layout::top_down(Align::LEFT),
        |ui| {
            components::card(ui, add);
        },
    );
    ui.add_space(CARD_GAP);
}

/// 分隔线；宽度跟随父容器。
fn hairline(ui: &mut Ui, p: &Palette) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, p.divider);
}

/// 带底色的居中胶囊（版本号等短标签）。
fn pill(ui: &mut Ui, text: &str, fill: Color32, fg: Color32) {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), FontId::proportional(12.0), fg);
    let size = galley.size() + Vec2::new(20.0, 8.0);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter().rect_filled(rect, 9.0, fill);
    ui.painter()
        .galley(rect.center() - galley.size() / 2.0, galley, fg);
}

/// 应用图标：圆角方形 + 柔和投影 + 极淡内描边。
///
/// 源图是「透明底 + 渐变字形」，本身没有白色底板：深色主题下投影直接衬在字形后面
/// 效果最好；浅色主题下投影会透过透明像素显成一块发灰的圆角方块，因此改为显式的
/// 白色圆角底板 + 更轻的投影 + 细描边，让图标在浅色背景上读起来像一枚应用图标。
fn hero_icon(ui: &mut Ui, p: &Palette, dark: bool, tex: &egui::TextureHandle) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(104.0), Sense::hover());
    if dark {
        let shadow = Shadow {
            offset: [0, 10],
            blur: 28,
            spread: 0,
            color: Color32::from_black_alpha(40),
        };
        ui.painter().add(shadow.as_shape(rect, 24.0));
        egui::Image::new((tex.id(), Vec2::splat(104.0)))
            .corner_radius(22.0)
            .paint_at(ui, rect);
        ui.painter().rect_stroke(
            rect,
            22.0,
            Stroke::new(1.0, Color32::from_white_alpha(24)),
            egui::StrokeKind::Inside,
        );
    } else {
        // 浅色主题：白色圆角底板比字形大一圈（128 vs 104），让透明底的字形像应用图标一样
        // 居中留白；投影很轻，避免在浅色背景上显成灰块。
        let tile = rect.expand(12.0);
        let radius = 30.0;
        let shadow = Shadow {
            offset: [0, 8],
            blur: 22,
            spread: 0,
            color: Color32::from_black_alpha(24),
        };
        ui.painter().add(shadow.as_shape(tile, radius));
        ui.painter()
            .rect_filled(tile, radius, Color32::from_rgb(255, 255, 255));
        egui::Image::new((tex.id(), Vec2::splat(104.0)))
            .corner_radius(22.0)
            .paint_at(ui, rect);
        ui.painter().rect_stroke(
            tile,
            radius,
            Stroke::new(1.0, p.outline_variant),
            egui::StrokeKind::Inside,
        );
    }
}

/// 图标资源不可用时的占位：主色圆角方块 + 字母 F。
fn hero_monogram(ui: &mut Ui, p: &Palette) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(104.0), Sense::hover());
    let shadow = Shadow {
        offset: [0, 10],
        blur: 28,
        spread: 0,
        color: Color32::from_black_alpha(40),
    };
    ui.painter().add(shadow.as_shape(rect, 24.0));
    ui.painter().rect_filled(rect, 24.0, p.primary);
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        "F",
        FontId::proportional(46.0),
        p.on_primary,
    );
}

// ---------------------------------------------------------------------------
// 内容块
// ---------------------------------------------------------------------------

/// 亮点：小图标 + 标题 + 两行说明（用于简介卡的三列）。
fn highlight(ui: &mut Ui, p: &Palette, icon: &str, title: &str, desc: &str) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let (rect, _) = ui.allocate_exact_size(Vec2::new(18.0, 20.0), Sense::hover());
        ui.painter().text(
            rect.center(),
            Align2::CENTER_CENTER,
            icon,
            FontId::proportional(16.0),
            p.primary,
        );
        ui.label(RichText::new(title).size(13.5).strong().color(p.on_surface));
    });
    ui.add_space(6.0);
    ui.add(Label::new(RichText::new(desc).size(12.0).color(p.on_surface_variant)).wrap());
}

/// 内核信息行：左侧标签、右侧值。
fn info_row(ui: &mut Ui, p: &Palette, label: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).size(13.0).color(p.on_surface_variant));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(RichText::new(value).size(13.0).strong().color(p.on_surface));
        });
    });
}

/// 多行内核信息，行间用发丝线分隔。
fn info_rows(ui: &mut Ui, p: &Palette, rows: &[(&str, &str)]) {
    for (i, (label, value)) in rows.iter().enumerate() {
        if i > 0 {
            ui.add_space(9.0);
            hairline(ui, p);
            ui.add_space(9.0);
        } else {
            ui.add_space(10.0);
        }
        info_row(ui, p, label, value);
    }
}

/// 外部链接行：标题 + 简短地址，右侧「打开」按钮 → `OpenUrl`。
fn link_row(
    ui: &mut Ui,
    lang: Lang,
    title: &str,
    display: &str,
    url: &str,
    actions: &mut Vec<AppAction>,
) {
    components::setting_row(ui, title, Some(display), |ui| {
        if components::outlined_button(ui, tr(lang, "打开", "Open"), Some(ph::ARROW_SQUARE_OUT))
            .clicked()
        {
            actions.push(AppAction::OpenUrl(url.to_string()));
        }
    });
}

/// 列表列：标题行（图标 + 标题）与若干条目。
fn list_col(ui: &mut Ui, p: &Palette, title: &str, icon: &str, color: Color32, items: &[&str]) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let (rect, _) = ui.allocate_exact_size(Vec2::new(18.0, 20.0), Sense::hover());
        ui.painter().text(
            rect.center(),
            Align2::CENTER_CENTER,
            icon,
            FontId::proportional(15.0),
            color,
        );
        ui.label(RichText::new(title).size(13.5).strong().color(p.on_surface));
    });
    ui.add_space(8.0);
    for item in items {
        bullet(ui, p, color, item);
        ui.add_space(5.0);
    }
}

/// 列表条目：固定尺寸的小图标 + 可换行文本（图标与首行文字对齐）。
fn bullet(ui: &mut Ui, p: &Palette, color: Color32, text: &str) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let (rect, _) = ui.allocate_exact_size(Vec2::new(16.0, 19.0), Sense::hover());
        ui.painter().text(
            rect.center(),
            Align2::CENTER_CENTER,
            if color == p.success {
                ph::CHECK
            } else {
                ph::MINUS
            },
            FontId::proportional(13.0),
            color,
        );
        ui.add(Label::new(RichText::new(text).size(13.0).color(p.on_surface)).wrap());
    });
}
