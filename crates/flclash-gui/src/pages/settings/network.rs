//! 网络 / Network — inbound listeners, proxy mode and core engine behaviour.
//! Every change here is applied to the running core (`apply = true`).

use eframe::egui::Ui;
use egui_phosphor::regular as ph;
use flclash_core::model::{CoreMode, FindProcessMode, Lang, LogLevel};

use crate::components;
use crate::i18n::tr;

use super::widgets::{footnote, hairline, segmented_field, text_row, toggle, CARD_GAP};
use super::{Field, SectionCtx};

fn log_level_options(lang: Lang) -> Vec<(LogLevel, String)> {
    vec![
        (LogLevel::Debug, tr(lang, "调试 Debug", "Debug").to_string()),
        (LogLevel::Info, tr(lang, "信息 Info", "Info").to_string()),
        (
            LogLevel::Warning,
            tr(lang, "警告 Warning", "Warning").to_string(),
        ),
        (LogLevel::Error, tr(lang, "错误 Error", "Error").to_string()),
        (
            LogLevel::Silent,
            tr(lang, "静默 Silent", "Silent").to_string(),
        ),
    ]
}

pub(super) fn ui(ui: &mut Ui, sx: &mut SectionCtx) {
    let lang = sx.lang;
    let p = sx.p;

    // ---- Listener & mode --------------------------------------------------
    components::card(ui, |ui| {
        components::section_title(ui, tr(lang, "连接与代理", "Connection & proxy"));

        text_row(
            ui,
            sx,
            Field::MixedPort,
            tr(lang, "混合端口", "Mixed port"),
            tr(
                lang,
                "本地同时提供 HTTP 与 SOCKS5 代理的端口，范围 1–65535；修改后需重新应用配置",
                "Single local port serving both HTTP and SOCKS5; range 1–65535. Re-applied when changed",
            ),
            "7890",
            None,
            110.0,
        );
        hairline(ui, p);

        toggle(
            ui,
            sx,
            tr(lang, "允许局域网连接", "Allow LAN"),
            tr(
                lang,
                "允许同一局域网内的设备通过本机端口共享代理",
                "Let other devices on the same LAN share this proxy through the local port",
            ),
            |s| s.allow_lan,
            |s, v| s.allow_lan = v,
            true,
        );
        hairline(ui, p);

        toggle(
            ui,
            sx,
            tr(lang, "IPv6", "IPv6"),
            tr(
                lang,
                "启用 IPv6 解析与流量处理；网络环境不支持时建议关闭",
                "Enable IPv6 resolution and handling; turn off if your network lacks IPv6",
            ),
            |s| s.ipv6,
            |s, v| s.ipv6 = v,
            true,
        );
        hairline(ui, p);

        components::setting_row(
            ui,
            tr(lang, "代理模式", "Proxy mode"),
            Some(tr(
                lang,
                "规则：按订阅规则分流；全局：所有流量走所选节点；直连：全部直接连接",
                "Rule: follow the profile's rules; Global: everything via the selected node; Direct: bypass all proxies",
            )),
            |ui| {
                let cur = sx.settings.mode;
                let opts = [
                    (CoreMode::Rule, tr(lang, "规则", "Rule")),
                    (CoreMode::Global, tr(lang, "全局", "Global")),
                    (CoreMode::Direct, tr(lang, "直连", "Direct")),
                ];
                segmented_field(ui, sx, "mode", &opts, cur, |s, v| s.mode = v, true);
            },
        );
    });
    ui.add_space(CARD_GAP);

    // ---- Core behaviour ---------------------------------------------------
    components::card(ui, |ui| {
        components::section_title(ui, tr(lang, "内核行为", "Core behaviour"));

        components::setting_row(
            ui,
            tr(lang, "日志等级", "Log level"),
            Some(tr(
                lang,
                "写入内核日志的详细程度；调试级别更占资源，仅排查问题时使用",
                "Verbosity of core logs; Debug is heavier and meant for troubleshooting only",
            )),
            |ui| {
                let cur = sx.settings.log_level;
                let selected = if cur == LogLevel::Unknown {
                    LogLevel::Info
                } else {
                    cur
                };
                let opts = log_level_options(lang);
                if let Some(v) =
                    components::dropdown(ui, "settings_log_level", &selected, &opts, 150.0)
                {
                    if v != cur {
                        sx.settings.log_level = v;
                        sx.changed(true);
                    }
                }
            },
        );
        hairline(ui, p);

        components::setting_row(
            ui,
            tr(lang, "进程匹配模式", "Find process mode"),
            Some(tr(
                lang,
                "规则按进程名匹配时获取进程信息的策略：严格模式仅匹配已知路径，关闭可减少开销",
                "How process names are resolved for process rules: Strict matches known paths only; Off reduces overhead",
            )),
            |ui| {
                let cur = sx.settings.find_process_mode;
                let opts = [
                    (FindProcessMode::Always, tr(lang, "始终", "Always")),
                    (FindProcessMode::Strict, tr(lang, "严格", "Strict")),
                    (FindProcessMode::Off, tr(lang, "关闭", "Off")),
                ];
                segmented_field(
                    ui,
                    sx,
                    "find_process_mode",
                    &opts,
                    cur,
                    |s, v| s.find_process_mode = v,
                    true,
                );
            },
        );
        hairline(ui, p);

        toggle(
            ui,
            sx,
            tr(lang, "统一延迟", "Unified delay"),
            tr(
                lang,
                "延迟测试使用统一的测试地址与超时，而不是各节点自带参数",
                "Apply one test URL and timeout to every delay test instead of per-node values",
            ),
            |s| s.unified_delay,
            |s, v| s.unified_delay = v,
            true,
        );
        hairline(ui, p);

        toggle(
            ui,
            sx,
            tr(lang, "TCP 并发", "TCP concurrency"),
            tr(
                lang,
                "对同一目标并发尝试多个节点，优先采用最先连通的结果",
                "Race multiple nodes for each connection and use the first to succeed",
            ),
            |s| s.tcp_concurrent,
            |s, v| s.tcp_concurrent = v,
            true,
        );

        ui.add_space(8.0);
        footnote(
            ui,
            p,
            ph::INFO,
            tr(
                lang,
                "网络改动会立即应用到运行中的内核；若配置尚未启动，则在下次启动时生效。",
                "Network changes are applied to a running core right away; otherwise they take effect on next start.",
            ),
        );
    });
}
