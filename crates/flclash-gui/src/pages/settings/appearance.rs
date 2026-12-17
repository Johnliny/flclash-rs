//! 外观 / Appearance — theme mode, color style, accent color, language and
//! proxy-list presentation. Everything here is purely visual and persisted
//! with `apply = false`: the shell re-themes immediately, the language applies
//! on the next frame and the Proxies page reads its display settings live.

use eframe::egui::{Color32, Ui};
use flclash_core::model::{
    ColorStyle, Lang, ProxiesDisplay, ProxiesLayout, ProxiesSort, ThemeMode, COLOR_PRESETS,
};

use crate::components;
use crate::i18n::tr;

use super::widgets::{hairline, segmented_field, swatch, toggle, CARD_GAP};
use super::SectionCtx;

fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb(
        ((hex >> 16) & 0xFF) as u8,
        ((hex >> 8) & 0xFF) as u8,
        (hex & 0xFF) as u8,
    )
}

pub(super) fn ui(ui: &mut Ui, sx: &mut SectionCtx) {
    let lang = sx.lang;
    let p = sx.p;

    // ---- Theme & colors ---------------------------------------------------
    components::card(ui, |ui| {
        components::section_title(ui, tr(lang, "主题与配色", "Theme & colors"));

        components::setting_row(
            ui,
            tr(lang, "主题模式", "Theme mode"),
            Some(tr(
                lang,
                "跟随系统会随桌面明暗外观自动切换",
                "System follows the desktop's light or dark appearance",
            )),
            |ui| {
                let cur = sx.settings.theme_mode;
                let opts = [
                    (ThemeMode::System, tr(lang, "跟随系统", "System")),
                    (ThemeMode::Light, tr(lang, "浅色", "Light")),
                    (ThemeMode::Dark, tr(lang, "深色", "Dark")),
                ];
                segmented_field(
                    ui,
                    sx,
                    "theme_mode",
                    &opts,
                    cur,
                    |s, v| s.theme_mode = v,
                    false,
                );
            },
        );
        hairline(ui, p);

        components::setting_row(
            ui,
            tr(lang, "配色风格", "Color style"),
            Some(tr(
                lang,
                "决定背景、卡片与控件的着色方式",
                "Controls how backgrounds, cards and controls are tinted",
            )),
            |ui| {
                let cur = sx.settings.color_style;
                let opts = [
                    (ColorStyle::Vivid, tr(lang, "鲜明", "Vivid")),
                    (ColorStyle::Tinted, tr(lang, "淡彩", "Tinted")),
                    (ColorStyle::Soft, tr(lang, "柔和", "Soft")),
                    (ColorStyle::Monochrome, tr(lang, "单色", "Monochrome")),
                ];
                segmented_field(
                    ui,
                    sx,
                    "color_style",
                    &opts,
                    cur,
                    |s, v| s.color_style = v,
                    false,
                );
            },
        );
        hairline(ui, p);

        components::setting_row(
            ui,
            tr(lang, "主题色", "Accent color"),
            Some(tr(
                lang,
                "用于按钮、选中状态与高亮",
                "Used for buttons, selections and highlights",
            )),
            |ui| {
                // `setting_row` 的控件区是 RTL 布局：`ui.horizontal` 会把子项从右往左排，
                // 因此 RTL 下按相反顺序遍历预设，视觉上仍保持 COLOR_PRESETS 的顺序（橙、蓝、紫…）。
                let rtl = ui.layout().prefer_right_to_left();
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    let presets: Vec<u32> = if rtl {
                        COLOR_PRESETS.iter().rev().copied().collect()
                    } else {
                        COLOR_PRESETS.to_vec()
                    };
                    for hex in presets {
                        let selected = sx.settings.primary_color == hex;
                        if swatch(ui, p, rgb(hex), selected).clicked() && !selected {
                            sx.settings.primary_color = hex;
                            sx.changed(false);
                        }
                    }
                });
            },
        );
        hairline(ui, p);

        toggle(
            ui,
            sx,
            tr(lang, "纯黑模式", "Pure black"),
            tr(
                lang,
                "深色主题下使用纯黑背景，更适合 OLED 屏幕",
                "Use a true-black background in dark mode — ideal for OLED screens",
            ),
            |s| s.pure_black,
            |s, v| s.pure_black = v,
            false,
        );
        hairline(ui, p);

        toggle(
            ui,
            sx,
            tr(lang, "填充前缀图标", "Filled prefix icons"),
            tr(
                lang,
                "导航与列表中的前缀图标使用实心样式",
                "Use filled glyphs for prefix icons in navigation and lists",
            ),
            |s| s.filled_prefix_icons,
            |s, v| s.filled_prefix_icons = v,
            false,
        );
    });
    ui.add_space(CARD_GAP);

    // ---- Language ---------------------------------------------------------
    components::card(ui, |ui| {
        components::section_title(ui, tr(lang, "语言", "Language"));
        components::setting_row(
            ui,
            tr(lang, "界面语言", "Interface language"),
            Some(tr(
                lang,
                "切换后立即生效，无需重启应用",
                "Applies immediately, no restart needed",
            )),
            |ui| {
                let cur = sx.settings.locale;
                let opts = [(Lang::Zh, "中文"), (Lang::En, "English")];
                segmented_field(ui, sx, "locale", &opts, cur, |s, v| s.locale = v, false);
            },
        );
    });
    ui.add_space(CARD_GAP);

    // ---- Proxy list presentation -----------------------------------------
    components::card(ui, |ui| {
        components::section_title(ui, tr(lang, "代理列表", "Proxy list"));

        components::setting_row(
            ui,
            tr(lang, "显示方式", "Display"),
            Some(tr(
                lang,
                "代理页使用列表或网格排列节点",
                "Arrange proxies as a list or a grid on the Proxies page",
            )),
            |ui| {
                let cur = sx.settings.proxies_display;
                let opts = [
                    (ProxiesDisplay::List, tr(lang, "列表", "List")),
                    (ProxiesDisplay::Grid, tr(lang, "网格", "Grid")),
                ];
                segmented_field(
                    ui,
                    sx,
                    "proxies_display",
                    &opts,
                    cur,
                    |s, v| s.proxies_display = v,
                    false,
                );
            },
        );
        hairline(ui, p);

        components::setting_row(
            ui,
            tr(lang, "排序方式", "Sort order"),
            Some(tr(
                lang,
                "代理页中节点分组内的排列顺序",
                "Ordering of nodes inside each group on the Proxies page",
            )),
            |ui| {
                let cur = sx.settings.proxies_sort;
                let opts = [
                    (ProxiesSort::Default, tr(lang, "默认", "Default")),
                    (ProxiesSort::Delay, tr(lang, "延迟", "Latency")),
                    (ProxiesSort::Name, tr(lang, "名称", "Name")),
                ];
                segmented_field(
                    ui,
                    sx,
                    "proxies_sort",
                    &opts,
                    cur,
                    |s, v| s.proxies_sort = v,
                    false,
                );
            },
        );
        hairline(ui, p);

        components::setting_row(
            ui,
            tr(lang, "布局密度", "Density"),
            Some(tr(
                lang,
                "控制代理卡片的间距与信息密度",
                "Spacing and information density of proxy cards",
            )),
            |ui| {
                let cur = sx.settings.proxies_layout;
                let opts = [
                    (ProxiesLayout::Loose, tr(lang, "宽松", "Loose")),
                    (ProxiesLayout::Standard, tr(lang, "标准", "Standard")),
                    (ProxiesLayout::Tight, tr(lang, "紧凑", "Tight")),
                ];
                segmented_field(
                    ui,
                    sx,
                    "proxies_layout",
                    &opts,
                    cur,
                    |s, v| s.proxies_layout = v,
                    false,
                );
            },
        );
        hairline(ui, p);

        toggle(
            ui,
            sx,
            tr(lang, "隐藏超时代理", "Hide timed-out proxies"),
            tr(
                lang,
                "延迟测试超时或不可用的节点将被折叠隐藏",
                "Collapse nodes whose delay test timed out or failed",
            ),
            |s| s.hide_timeout_proxies,
            |s, v| s.hide_timeout_proxies = v,
            false,
        );
    });
}
