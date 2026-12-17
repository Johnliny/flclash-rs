//! 通用 / General — startup behaviour, system integration and delay-test
//! options. System proxy and autostart go through the dedicated shell actions
//! (`SetSystemProxy` / `SetAutostart`), which persist the setting and perform
//! the OS side effect themselves; everything else is a plain settings change.

use eframe::egui::Ui;
use egui_phosphor::regular as ph;

use crate::app::AppAction;
use crate::components;
use crate::i18n::tr;

use super::widgets::{footnote, hairline, text_row, toggle, CARD_GAP};
use super::{Field, SectionCtx};

pub(super) fn ui(ui: &mut Ui, sx: &mut SectionCtx) {
    let lang = sx.lang;
    let p = sx.p;

    // ---- Startup & running ------------------------------------------------
    components::card(ui, |ui| {
        components::section_title(ui, tr(lang, "启动与运行", "Startup & running"));

        toggle(
            ui,
            sx,
            tr(lang, "自动运行", "Auto run"),
            tr(
                lang,
                "启动应用后自动连接当前配置",
                "Connect the current profile as soon as the app starts",
            ),
            |s| s.auto_run,
            |s, v| s.auto_run = v,
            false,
        );
        hairline(ui, p);

        // Autostart is a shell side effect: push SetAutostart, which writes or
        // removes the autostart entry and persists `auto_launch` itself.
        let mut auto_launch = sx.settings.auto_launch;
        if components::toggle_row(
            ui,
            tr(lang, "开机自启动", "Launch at login"),
            Some(tr(
                lang,
                "登录桌面后自动启动应用（写入 autostart 项）",
                "Start the app automatically after logging in (writes an autostart entry)",
            )),
            &mut auto_launch,
        ) {
            sx.settings.auto_launch = auto_launch;
            sx.actions.push(AppAction::SetAutostart(auto_launch));
            sx.note_saved();
        }
        hairline(ui, p);

        toggle(
            ui,
            sx,
            tr(lang, "静默启动", "Silent launch"),
            tr(
                lang,
                "启动时隐藏主窗口，仅在托盘中运行",
                "Start without showing the main window, staying in the tray",
            ),
            |s| s.silent_launch,
            |s, v| s.silent_launch = v,
            false,
        );
        hairline(ui, p);

        toggle(
            ui,
            sx,
            tr(lang, "退出时最小化", "Minimize on exit"),
            tr(
                lang,
                "关闭主窗口时最小化到托盘，而不是退出应用",
                "Closing the main window minimizes to the tray instead of quitting",
            ),
            |s| s.minimize_on_exit,
            |s, v| s.minimize_on_exit = v,
            false,
        );
    });
    ui.add_space(CARD_GAP);

    // ---- System integration ----------------------------------------------
    components::card(ui, |ui| {
        components::section_title(ui, tr(lang, "系统集成", "System integration"));

        // System proxy is a shell side effect as well: `SetSystemProxy` flips
        // the desktop proxy and persists `system_proxy` itself.
        let mut system_proxy = sx.settings.system_proxy;
        if components::toggle_row(
            ui,
            tr(lang, "系统代理", "System proxy"),
            Some(tr(
                lang,
                "将桌面的 HTTP/HTTPS 代理指向本地混合端口",
                "Point the desktop HTTP/HTTPS proxy at the local mixed port",
            )),
            &mut system_proxy,
        ) {
            sx.settings.system_proxy = system_proxy;
            sx.actions.push(AppAction::SetSystemProxy(system_proxy));
            sx.note_saved();
        }
        hairline(ui, p);

        toggle(
            ui,
            sx,
            tr(lang, "仪表盘显示出口地址", "Show outbound address"),
            tr(
                lang,
                "在仪表盘展示当前出口 IP 与归属地（需内核支持）",
                "Show the current outbound IP and location on the dashboard (when supported by the core)",
            ),
            |s| s.dashboard_exit_address,
            |s, v| s.dashboard_exit_address = v,
            false,
        );
    });
    ui.add_space(CARD_GAP);

    // ---- Delay test -------------------------------------------------------
    components::card(ui, |ui| {
        components::section_title(ui, tr(lang, "延迟测试", "Delay test"));

        text_row(
            ui,
            sx,
            Field::DelayUrl,
            tr(lang, "测试地址", "Test URL"),
            tr(
                lang,
                "节点延迟测试使用的 URL，应返回 204 或 200；留空则恢复默认值",
                "URL used for proxy delay tests; should return 204 or 200. Leave empty to restore the default",
            ),
            "https://www.gstatic.com/generate_204",
            None,
            300.0,
        );
        hairline(ui, p);

        text_row(
            ui,
            sx,
            Field::DelayTimeout,
            tr(lang, "测试超时", "Timeout"),
            tr(
                lang,
                "单次测试的最长等待时间，0 表示使用内核默认值",
                "Maximum wait per test; 0 uses the core default",
            ),
            "5000",
            Some("ms"),
            110.0,
        );

        ui.add_space(8.0);
        footnote(
            ui,
            p,
            ph::INFO,
            tr(
                lang,
                "地址与超时在下次延迟测试时生效，无需重启内核。",
                "The URL and timeout apply to the next delay test without restarting the core.",
            ),
        );
    });
}
