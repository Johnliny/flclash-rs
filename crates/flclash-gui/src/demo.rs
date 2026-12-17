//! Demo / screenshot automation for FlClash RS.
//!
//! Two modes are supported:
//!
//! * `--screenshot <dir>` runs a built-in synthetic tour: a rich fixture snapshot
//!   (realistic groups, nodes, delays, connections, logs, DNS entries) is
//!   injected into the shell so every page can be rendered deterministically
//!   without starting the core or touching the network.
//! * `--demo <file|dir>` runs a scripted demo (see [`parse_script`]). The script
//!   starts with `synthetic` or `live`; in `live` mode actions are forwarded to
//!   the real engine and waits poll the snapshot.
//!
//! Script format (one command per line, `#` comments):
//! ```text
//! synthetic
//! page dashboard
//! wait 400
//! shot 01-dashboard
//! mode global
//! page proxies
//! shot 02-proxies
//! quit
//! ```

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicUsize;
use std::sync::Arc;
use std::time::Instant;

use flclash_core::model::*;

use crate::app::Page;

/// Default output directory for the `--screenshot` tour.
pub const DEFAULT_SCREENSHOT_DIR: &str = "docs/screenshots";

/// Built-in screenshot tour (synthetic fixture, every main page).
pub const BUILTIN_TOUR: &str = r#"
# Built-in --screenshot tour: deterministic synthetic fixture.
synthetic
page dashboard
wait 500
shot 01-dashboard
page proxies
wait 500
shot 02-proxies
page profiles
wait 500
shot 03-profiles
page requests
wait 500
shot 04-requests-connections
page logs
wait 500
shot 05-logs
page settings
wait 500
shot 06-settings
page about
wait 500
shot 07-about
quit
"#;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DemoStep {
    /// Switch the shell to the rich synthetic fixture snapshot.
    Synthetic,
    /// Switch the shell back to the real engine snapshot (default).
    Live,
    /// Navigate to a page.
    Page(Page),
    /// Requests page sub-tab: `connections` or `dns`.
    RequestsTab(String),
    /// Settings page section: free-form name passed to the settings page state.
    SettingsSection(String),
    /// Open the profile editor (`id` or the current profile).
    EditProfile(Option<i64>),
    /// Open the add-profile dialog: `url`, `file` or `custom`.
    AddProfile(String),
    /// Open the delete-profile confirmation for `id` (or the current/first profile).
    DeleteProfile(Option<i64>),
    /// Close any open profile add/edit/delete dialog.
    CloseDialogs,
    /// Open the connection detail modal (`id` or the first connection).
    ConnDetail(Option<u64>),
    /// Open the DNS query detail modal (first DNS entry).
    DnsDetail,
    /// Open (or close) the "close all connections" confirmation dialog.
    ConfirmCloseAll(bool),
    /// Pause the logs page (freeze the view).
    LogsPaused,
    /// Clear the logs page (show the empty state).
    LogsCleared,
    /// Switch the UI language: `zh` or `en`.
    Locale(String),
    /// Switch the theme mode: `dark`, `light` or `system`.
    Theme(String),
    /// Live engine: connect and apply the current profile (or just connect).
    Connect,
    /// Live engine: stop the engine and disconnect the core.
    Disconnect,
    /// Live engine: apply the current profile and start the engine.
    StartEngine,
    /// Live engine: stop the engine (keep the core connected).
    StopEngine,
    /// Live engine: apply a profile by id (or the current profile) without starting.
    ApplyProfile(Option<i64>),
    /// Live engine: refresh a URL profile (or the current URL profile).
    RefreshProfile(Option<i64>),
    /// Change the proxy mode; mutates the synthetic snapshot in demo mode.
    Mode(CoreMode),
    /// Select a proxy in a group (`group|proxy`); mutates the synthetic snapshot.
    SelectProxy { group: String, proxy: String },
    /// Run a delay test for a proxy name (demo mode: updates synthetic history).
    TestDelay(String),
    /// Probe the exit IP (live only; demo mode sets a synthetic result).
    Probe,
    /// Demo mode: simulate a failed exit-IP probe (optional error text).
    /// Live mode: triggers a real probe (the engine records any failure).
    ProbeFail(Option<String>),
    /// Refresh proxy states (no-op in demo mode).
    RefreshStates,
    /// Show a toast.
    Toast { level: NoticeLevel, text: String },
    /// Sleep for N milliseconds.
    Wait(u64),
    /// Wait until the snapshot reports `connected` (bounded by timeout ms).
    WaitConnected(u64),
    /// Wait until the snapshot engine is `running` (bounded by timeout ms).
    WaitRunning(u64),
    /// Wait for N rendered frames.
    Frames(u32),
    /// Take a screenshot saved as `<out_dir>/<name>.png`.
    Shot(String),
    /// Quit the application (bypasses close-to-tray).
    Quit,
}

/// Parse an optional id argument where `off` means "close".
/// `None` → open the default item; `Some(0)` → close the open detail.
fn parse_off_id(arg: Option<&str>) -> Option<u64> {
    match arg {
        None => None,
        Some(v) if v.eq_ignore_ascii_case("off") || v.eq_ignore_ascii_case("none") => Some(0),
        Some(v) => v.parse().ok().or(Some(0)),
    }
}

/// Parse a demo script. Unknown lines are reported to stderr and skipped.
pub fn parse_script(text: &str) -> Vec<DemoStep> {
    let mut steps = Vec::new();
    for (lineno, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = line.split_whitespace().collect();
        let step = match parts[0] {
            "synthetic" => Some(DemoStep::Synthetic),
            "live" => Some(DemoStep::Live),
            "page" => parts.get(1).and_then(|p| parse_page(p)).map(DemoStep::Page),
            "requests-tab" => parts.get(1).map(|t| DemoStep::RequestsTab((*t).to_string())),
            "settings-section" => parts.get(1).map(|s| DemoStep::SettingsSection((*s).to_string())),
            "edit-profile" => Some(DemoStep::EditProfile(parts.get(1).and_then(|s| s.parse().ok()))),
            "add-profile" => Some(DemoStep::AddProfile(
                parts.get(1).copied().unwrap_or("url").to_string(),
            )),
            "close-dialogs" => Some(DemoStep::CloseDialogs),
            "delete-profile" => Some(DemoStep::DeleteProfile(
                parts.get(1).and_then(|s| s.parse().ok()),
            )),
            "conn-detail" => Some(DemoStep::ConnDetail(parse_off_id(parts.get(1).copied()))),
            "dns-detail" => Some(DemoStep::DnsDetail),
            "confirm-close-all" => Some(DemoStep::ConfirmCloseAll(!matches!(
                parts.get(1).copied(),
                Some("off") | Some("none")
            ))),
            "logs-paused" => Some(DemoStep::LogsPaused),
            "logs-cleared" => Some(DemoStep::LogsCleared),
            "locale" => parts.get(1).map(|v| DemoStep::Locale((*v).to_string())),
            "theme" => parts.get(1).map(|v| DemoStep::Theme((*v).to_string())),
            "connect" => Some(DemoStep::Connect),
            "disconnect" => Some(DemoStep::Disconnect),
            "start-engine" => Some(DemoStep::StartEngine),
            "stop-engine" => Some(DemoStep::StopEngine),
            "apply-profile" => Some(DemoStep::ApplyProfile(
                parts.get(1).and_then(|s| s.parse().ok()),
            )),
            "refresh-profile" => Some(DemoStep::RefreshProfile(
                parts.get(1).and_then(|s| s.parse().ok()),
            )),
            "mode" => parts.get(1).and_then(|m| parse_mode(m)).map(DemoStep::Mode),
            "select-proxy" => {
                let rest = parts[1..].join(" ");
                rest.split_once('|').map(|(g, p)| DemoStep::SelectProxy {
                    group: g.trim().to_string(),
                    proxy: p.trim().to_string(),
                })
            }
            "test-delay" => parts.get(1).map(|p| DemoStep::TestDelay((*p).to_string())),
            "probe" => Some(DemoStep::Probe),
            "probe-fail" => Some(DemoStep::ProbeFail(
                parts
                    .get(1..)
                    .map(|p| p.join(" "))
                    .filter(|s| !s.is_empty()),
            )),
            "refresh-states" => Some(DemoStep::RefreshStates),
            "toast" => {
                let level = match parts.get(1).copied().unwrap_or("info") {
                    "success" => NoticeLevel::Success,
                    "warning" => NoticeLevel::Warning,
                    "error" => NoticeLevel::Error,
                    _ => NoticeLevel::Info,
                };
                let text = parts.get(2..).map(|w| w.join(" ")).unwrap_or_default();
                Some(DemoStep::Toast { level, text })
            }
            "wait" => Some(DemoStep::Wait(parts.get(1).and_then(|s| s.parse().ok()).unwrap_or(400))),
            "wait-connected" => Some(DemoStep::WaitConnected(
                parts.get(1).and_then(|s| s.parse().ok()).unwrap_or(15_000),
            )),
            "wait-running" => Some(DemoStep::WaitRunning(
                parts.get(1).and_then(|s| s.parse().ok()).unwrap_or(15_000),
            )),
            "frames" => Some(DemoStep::Frames(parts.get(1).and_then(|s| s.parse().ok()).unwrap_or(2))),
            "shot" => {
                // The shot name is the rest of the line, so spaces are allowed.
                let rest = line.strip_prefix("shot").unwrap_or("").trim();
                if rest.is_empty() {
                    None
                } else {
                    Some(DemoStep::Shot(sanitize_shot_name(rest)))
                }
            }
            "quit" => Some(DemoStep::Quit),
            other => {
                eprintln!("[demo] line {}: unknown command `{other}`", lineno + 1);
                None
            }
        };
        if let Some(step) = step {
            steps.push(step);
        }
    }
    steps
}

fn parse_page(s: &str) -> Option<Page> {
    Some(match s.to_ascii_lowercase().as_str() {
        "dashboard" | "home" => Page::Dashboard,
        "proxies" | "proxy" => Page::Proxies,
        "profiles" | "profile" => Page::Profiles,
        "requests" | "connections" => Page::Requests,
        "logs" | "log" => Page::Logs,
        "settings" => Page::Settings,
        "about" => Page::About,
        _ => return None,
    })
}

fn parse_mode(s: &str) -> Option<CoreMode> {
    Some(match s.to_ascii_lowercase().as_str() {
        "rule" => CoreMode::Rule,
        "global" => CoreMode::Global,
        "direct" => CoreMode::Direct,
        _ => return None,
    })
}

fn sanitize_shot_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' { c } else { '-' })
        .collect();
    if cleaned.ends_with(".png") {
        cleaned
    } else {
        format!("{cleaned}.png")
    }
}

/// Load a demo script from a file, or `<dir>/demo.script` when given a directory.
pub fn load_script(path: &Path) -> Option<Vec<DemoStep>> {
    let file = if path.is_dir() {
        let candidates = ["demo.script", "demo.txt", "script"];
        candidates
            .iter()
            .map(|c| path.join(c))
            .find(|p| p.is_file())?
    } else if path.is_file() {
        path.to_path_buf()
    } else {
        eprintln!("[demo] script not found: {}", path.display());
        return None;
    };
    match std::fs::read_to_string(&file) {
        Ok(text) => {
            let steps = parse_script(&text);
            if steps.is_empty() {
                eprintln!("[demo] script {} has no steps", file.display());
                None
            } else {
                Some(steps)
            }
        }
        Err(e) => {
            eprintln!("[demo] failed to read {}: {e}", file.display());
            None
        }
    }
}

/// Where a demo run should write its screenshots.
pub fn demo_out_dir(demo: &Path, screenshot_dir: Option<&Path>) -> PathBuf {
    if let Some(dir) = screenshot_dir {
        return dir.to_path_buf();
    }
    if demo.is_dir() {
        demo.to_path_buf()
    } else {
        demo.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| PathBuf::from("."))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitCond {
    Connected,
    Running,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutoState {
    /// The next step is ready to execute.
    Ready,
    /// Sleeping until the deadline.
    WaitTime(Instant),
    /// Waiting for a snapshot condition, bounded by a deadline.
    WaitCond(WaitCond, Instant),
    /// Waiting for N frames to render.
    WaitFrames(u32),
    /// Waiting for a screenshot callback; `expected` is the completed count.
    WaitShot { expected: usize, deadline: Instant },
}

/// Runtime state of a demo / screenshot script.
pub struct Automation {
    pub steps: Vec<DemoStep>,
    pub index: usize,
    pub out_dir: PathBuf,
    pub shots_done: Arc<AtomicUsize>,
    pub state: AutoState,
    pub quit_issued: bool,
}

impl Automation {
    pub fn new(steps: Vec<DemoStep>, out_dir: PathBuf) -> Self {
        Automation {
            steps,
            index: 0,
            out_dir,
            shots_done: Arc::new(AtomicUsize::new(0)),
            state: AutoState::Ready,
            quit_issued: false,
        }
    }

    pub fn current(&self) -> Option<&DemoStep> {
        self.steps.get(self.index)
    }

    /// Advance to the next step and mark it ready.
    pub fn advance(&mut self) {
        self.index += 1;
        self.state = AutoState::Ready;
    }

    pub fn finished(&self) -> bool {
        self.index >= self.steps.len()
    }
}

/// Compute a delay classification for a synthetic node.
fn delay_history(base: i64, now_ms: i64, phase: i64) -> Vec<DelayRecord> {
    (0..6)
        .map(|i| {
            let jitter = ((phase * 7 + i * 13) % 17) - 8;
            DelayRecord {
                time: now_ms - (6 - i) * 20_000,
                delay: (base + jitter).max(1),
            }
        })
        .collect()
}

/// A rich, deterministic fixture used by `--screenshot` and `synthetic` demos.
pub fn synthetic_snapshot(now_ms: i64) -> EngineSnapshot {
    // ------------------------------------------------------------------ nodes
    // (display name, protocol label, base delay ms; 0 = failed, -1 = timeout)
    let node_defs: &[(&str, &str, i64)] = &[
        ("香港 01 · AnyTLS", "AnyTLS", 42),
        ("香港 02 · AnyTLS", "AnyTLS", 58),
        ("香港 03 · Trojan", "Trojan", 71),
        ("日本 东京 01", "Shadowsocks", 86),
        ("日本 东京 02", "VLESS", 64),
        ("新加坡 01", "Hysteria2", 112),
        ("新加坡 02", "TUIC", 95),
        ("台湾 01", "Trojan", 68),
        ("韩国 首尔 01", "VMess", 77),
        ("美国 洛杉矶 01", "AnyTLS", 168),
        ("美国 圣何塞 01", "VLESS", 183),
        ("英国 伦敦 01", "Shadowsocks", 214),
        ("德国 法兰克福 01", "Trojan", 226),
        ("加拿大 多伦多 01", "Hysteria2", 241),
        ("澳洲 悉尼 01", "VMess", 198),
        ("法国 巴黎 01", "TUIC", 0),
        ("荷兰 阿姆斯特丹 01", "VLESS", 252),
    ];

    let mut nodes: Vec<NodeInfo> = Vec::new();
    let mut proxy_states: BTreeMap<String, ProxyState> = BTreeMap::new();
    for (i, (name, kind, base)) in node_defs.iter().enumerate() {
        nodes.push(NodeInfo {
            name: (*name).to_string(),
            kind: (*kind).to_string(),
            provider: Some("SharkCloud".to_string()),
        });
        let state = if *base < 0 {
            ProxyState {
                name: (*name).to_string(),
                udp: true,
                alive: false,
                history: vec![DelayRecord {
                    time: now_ms - 60_000,
                    delay: -1,
                }],
            }
        } else if *base == 0 {
            ProxyState {
                name: (*name).to_string(),
                udp: true,
                alive: false,
                history: vec![DelayRecord {
                    time: now_ms - 45_000,
                    delay: 0,
                }],
            }
        } else {
            ProxyState {
                name: (*name).to_string(),
                udp: true,
                alive: true,
                history: delay_history(*base, now_ms, i as i64),
            }
        };
        proxy_states.insert((*name).to_string(), state);
    }
    let node_names: Vec<String> = nodes.iter().map(|n| n.name.clone()).collect();

    // ----------------------------------------------------------------- groups
    let mut select_all = vec![
        "自动选择".to_string(),
        "故障转移".to_string(),
        "负载均衡".to_string(),
    ];
    select_all.extend(node_names.clone());

    let mut global_all = vec![
        "节点选择".to_string(),
        "自动选择".to_string(),
        "故障转移".to_string(),
        "负载均衡".to_string(),
        "DIRECT".to_string(),
    ];
    global_all.extend(node_names.clone());

    let groups = vec![
        GroupInfo {
            name: "GLOBAL".into(),
            kind: "select".into(),
            now: Some("节点选择".into()),
            all: Some(global_all),
            test_url: None,
            expected_status: None,
            fixed: None,
            hidden: false,
            icon: None,
        },
        GroupInfo {
            name: "节点选择".into(),
            kind: "select".into(),
            now: Some("香港 01 · AnyTLS".into()),
            all: Some(select_all.clone()),
            test_url: Some("https://www.gstatic.com/generate_204".into()),
            expected_status: None,
            fixed: None,
            hidden: false,
            icon: None,
        },
        GroupInfo {
            name: "自动选择".into(),
            kind: "url-test".into(),
            now: Some("香港 01 · AnyTLS".into()),
            all: Some(node_names.clone()),
            test_url: Some("https://www.gstatic.com/generate_204".into()),
            expected_status: Some("香港 01 · AnyTLS".into()),
            fixed: None,
            hidden: false,
            icon: None,
        },
        GroupInfo {
            name: "故障转移".into(),
            kind: "fallback".into(),
            now: Some("香港 01 · AnyTLS".into()),
            all: Some(node_names.clone()),
            test_url: Some("https://www.gstatic.com/generate_204".into()),
            expected_status: Some("日本 东京 02".into()),
            fixed: Some("香港 01 · AnyTLS".into()),
            hidden: false,
            icon: None,
        },
        GroupInfo {
            name: "负载均衡".into(),
            kind: "load-balance".into(),
            now: Some("香港 01 · AnyTLS".into()),
            all: Some(node_names.clone()),
            test_url: Some("https://www.gstatic.com/generate_204".into()),
            expected_status: None,
            fixed: None,
            hidden: false,
            icon: None,
        },
    ];
    let order: Vec<String> = groups.iter().map(|g| g.name.clone()).collect();

    // ----------------------------------------------------------------- general
    let mut selections: BTreeMap<String, String> = BTreeMap::new();
    for g in &groups {
        if let Some(now) = &g.now {
            selections.insert(g.name.clone(), now.clone());
        }
    }
    let general = GeneralState {
        seq: 42,
        port: 7890,
        socks_port: 7891,
        mixed_port: 7890,
        allow_lan: false,
        bind_address: "*".into(),
        mode: CoreMode::Rule,
        log_level: LogLevel::Info,
        ipv6: false,
        unified_delay: true,
        tcp_concurrent: true,
        find_process_mode: FindProcessMode::Strict,
        selections,
    };

    // ----------------------------------------------------------------- traffic
    let mut traffic_history: VecDeque<TrafficPoint> = VecDeque::new();
    for i in 0..90u64 {
        let t = now_ms - ((90 - i) as i64) * 1000;
        let wave = ((i as f64) * 0.32).sin().abs();
        let spiky = if i % 29 == 0 { 1.8 } else { 1.0 };
        let noise = ((i * 37 + 11) % 23) as f64 / 23.0;
        let down = (38_000.0 + wave * 52_000.0 + noise * 14_000.0) * spiky;
        let up = (6_500.0 + wave * 9_500.0 + noise * 3_000.0) * spiky;
        traffic_history.push_back(TrafficPoint {
            time: t,
            up: up as u64,
            down: down as u64,
        });
    }
    let traffic = Traffic {
        up: 12_420,
        down: 87_360,
        total_up: 1_284_000_000,
        total_down: 9_352_000_000,
    };

    // ------------------------------------------------------------- connections
    // (id, host, port, network, process, chains, rule, rule_payload, up, down, age_s)
    let conn_defs: &[(u64, &str, u16, &str, &str, &[&str], &str, &str, u64, u64, i64)] = &[
        (
            2101,
            "www.google.com",
            443,
            "tcp",
            "chrome",
            &["香港 01 · AnyTLS", "节点选择"],
            "RuleSet",
            "geosite",
            124_800,
            3_420_000,
            72,
        ),
        (
            2102,
            "www.youtube.com",
            443,
            "tcp",
            "firefox",
            &["美国 洛杉矶 01", "节点选择"],
            "RuleSet",
            "geosite",
            2_180_000,
            28_400_000,
            92,
        ),
        (
            2103,
            "api.telegram.org",
            443,
            "tcp",
            "telegram-desktop",
            &["新加坡 01", "自动选择"],
            "RuleSet",
            "geosite",
            86_400,
            1_260_000,
            58,
        ),
        (
            2104,
            "149.154.167.50",
            443,
            "udp",
            "telegram-desktop",
            &["新加坡 01", "自动选择"],
            "RuleSet",
            "geosite",
            64_200,
            980_000,
            41,
        ),
        (
            2105,
            "github.com",
            443,
            "tcp",
            "git",
            &["日本 东京 02", "节点选择"],
            "DOMAIN-SUFFIX",
            "github.com",
            48_200,
            1_280_000,
            310,
        ),
        (
            2106,
            "cdn.jsdelivr.net",
            443,
            "tcp",
            "chrome",
            &["日本 东京 01", "节点选择"],
            "RuleSet",
            "geosite",
            32_100,
            742_000,
            126,
        ),
        (
            2107,
            "www.baidu.com",
            443,
            "tcp",
            "chrome",
            &["DIRECT"],
            "GEOIP",
            "CN",
            21_600,
            286_000,
            204,
        ),
        (
            2108,
            "1.1.1.1",
            53,
            "udp",
            "systemd-resolved",
            &["香港 02 · AnyTLS", "节点选择"],
            "MATCH",
            "",
            4_800,
            12_400,
            37,
        ),
        (
            2109,
            "store.steampowered.com",
            443,
            "tcp",
            "steam",
            &["日本 东京 01", "节点选择"],
            "RuleSet",
            "geosite",
            358_000,
            6_120_000,
            488,
        ),
        (
            2110,
            "raw.githubusercontent.com",
            443,
            "tcp",
            "curl",
            &["美国 圣何塞 01", "节点选择"],
            "DOMAIN-SUFFIX",
            "githubusercontent.com",
            15_200,
            438_000,
            23,
        ),
    ];
    let connections: Vec<ConnectionInfo> = conn_defs
        .iter()
        .map(|(id, host, port, network, process, chains, rule, payload, up, down, age)| {
            let direct = chains.first().copied() == Some("DIRECT");
            ConnectionInfo {
                id: *id,
                start: now_ms - age * 1000,
                network: (*network).to_string(),
                source_ip: "127.0.0.1".into(),
                source_port: Some(40_000 + (*id as u16 % 1000)),
                destination_ip: Some(match *host {
                    "www.baidu.com" => "110.242.68.66".into(),
                    "www.google.com" => "142.250.72.196".into(),
                    "www.youtube.com" => "142.250.72.206".into(),
                    "github.com" => "140.82.121.4".into(),
                    "1.1.1.1" => "1.1.1.1".into(),
                    "149.154.167.50" => "149.154.167.50".into(),
                    _ => "203.0.113.77".into(),
                }),
                destination_port: Some(*port),
                host: Some((*host).to_string()),
                sniff_host: None,
                inbound_type: "mixed".into(),
                inbound_ip: Some("127.0.0.1".into()),
                inbound_port: Some(7890),
                inbound_name: None,
                inbound_user: None,
                dns_mode: Some("fake-ip".into()),
                uid: Some(1000),
                process: Some((*process).to_string()),
                process_path: Some(format!("/usr/bin/{process}")),
                remote_destination: Some(format!("{host}:{port}")),
                source_geo_ip: Some("LAN".into()),
                destination_geo_ip: Some(if direct { "CN" } else { "US" }.into()),
                source_asn: Some("AS0".into()),
                destination_asn: Some(if direct { "AS4134" } else { "AS15169" }.into()),
                rematch_name: None,
                special_rules: Vec::new(),
                special_proxy: None,
                mitm: false,
                mitm_refused: false,
                chains: chains.iter().map(|c| (*c).to_string()).collect(),
                provider_chains: Vec::new(),
                rule: (*rule).to_string(),
                rule_payload: (*payload).to_string(),
                rule_index: None,
                upload: *up,
                download: *down,
                failure: None,
                timing: None,
                dns_queries: Vec::new(),
            }
        })
        .collect();
    let conn_stats = ConnectionStats {
        open: connections.len() as u64,
        udp_flows: 2,
        nat_slots: 23,
    };

    // -------------------------------------------------------------------- logs
    let log_defs: &[(LogLevel, &str, i64)] = &[
        (LogLevel::Info, "Start initial tradition engine", 24_000),
        (LogLevel::Info, "[DNS] www.google.com --> 142.250.72.196", 23_500),
        (LogLevel::Debug, "[Sniffer] sniffed host www.youtube.com from TLS SNI", 22_800),
        (
            LogLevel::Info,
            "[TCP] 127.0.0.1:44321 --> www.google.com:443 match RuleSet(geosite) using 香港 01 · AnyTLS",
            22_100,
        ),
        (
            LogLevel::Info,
            "[TCP] 127.0.0.1:44322 --> github.com:443 match DomainSuffix(github.com) using 日本 东京 02",
            21_400,
        ),
        (LogLevel::Debug, "[TCP] dial 日本 东京 02 (match DomainSuffix/github.com)", 21_390),
        (LogLevel::Info, "[DNS] api.telegram.org --> 149.154.167.50", 20_900),
        (
            LogLevel::Info,
            "[TCP] 127.0.0.1:44323 --> api.telegram.org:443 match RuleSet(geosite) using 新加坡 01",
            20_800,
        ),
        (
            LogLevel::Info,
            "[UDP] 127.0.0.1:5353 --> 1.1.1.1:53 match Match using 香港 02 · AnyTLS",
            20_100,
        ),
        (
            LogLevel::Warning,
            "[DNS] fallback upstream https://dns.alidns.com/dns-query timed out, retrying",
            19_400,
        ),
        (LogLevel::Info, "[DNS] fallback query succeeded via https://doh.pub/dns-query", 19_200),
        (
            LogLevel::Info,
            "[TCP] 127.0.0.1:44324 --> www.youtube.com:443 match RuleSet(geosite) using 美国 洛杉矶 01",
            18_900,
        ),
        (
            LogLevel::Info,
            "[TCP] 127.0.0.1:44325 --> www.baidu.com:443 match GeoIP(CN) using DIRECT",
            18_200,
        ),
        (LogLevel::Info, "[DNS] www.baidu.com --> 110.242.68.66", 18_150),
        (
            LogLevel::Debug,
            "[TCP] dial DIRECT (match GeoIP/CN) 127.0.0.1:44325 --> www.baidu.com:443",
            18_100,
        ),
        (
            LogLevel::Error,
            "[TCP] dial 法国 巴黎 01 error: i/o timeout",
            17_500,
        ),
        (LogLevel::Warning, "[Proxy] 法国 巴黎 01 is unavailable, skipping fallback", 17_450),
        (
            LogLevel::Info,
            "[TCP] 127.0.0.1:44326 --> store.steampowered.com:443 match RuleSet(geosite) using 日本 东京 01",
            16_800,
        ),
        (LogLevel::Debug, "[UDP] 127.0.0.1:44327 --> 149.154.167.50:443 match RuleSet(geosite)", 16_300),
        (
            LogLevel::Info,
            "[TCP] 127.0.0.1:44328 --> raw.githubusercontent.com:443 match DomainSuffix(githubusercontent.com) using 美国 圣何塞 01",
            15_600,
        ),
        (LogLevel::Debug, "[DNS] cache hit raw.githubusercontent.com A 185.199.108.133", 15_590),
        (
            LogLevel::Info,
            "[TCP] 127.0.0.1:44329 --> cdn.jsdelivr.net:443 match RuleSet(geosite) using 日本 东京 01",
            15_000,
        ),
        (LogLevel::Info, "[DNS] cdn.jsdelivr.net --> 151.101.1.229", 14_950),
        (LogLevel::Debug, "[Sniffer] sniffed host cdn.jsdelivr.net from TLS SNI", 14_900),
        (LogLevel::Info, "Traffic monitor started on 127.0.0.1:7890", 14_000),
    ];
    let logs: VecDeque<LogEntry> = log_defs
        .iter()
        .map(|(level, text, ago)| LogEntry {
            level: *level,
            time: now_ms - ago * 100,
            text: (*text).to_string(),
        })
        .collect();

    // --------------------------------------------------------------------- DNS
    let dns_defs: &[(&str, &str, &str, &str, bool, &[&str], &str, i64, i64)] = &[
        ("www.google.com", "A", "rule", "https://doh.pub/dns-query", false, &["142.250.72.196"], "NOERROR", 18, 1_200),
        ("api.telegram.org", "A", "rule", "https://doh.pub/dns-query", false, &["149.154.167.50"], "NOERROR", 24, 2_300),
        ("github.com", "A", "rule", "https://doh.pub/dns-query", true, &["140.82.121.4"], "NOERROR", 6, 3_800),
        ("www.youtube.com", "A", "rule", "https://dns.alidns.com/dns-query", false, &["142.250.72.206"], "NOERROR", 31, 4_100),
        ("push.apple.com", "AAAA", "app", "system", true, &["2620:149:af0::10"], "NOERROR", 2, 5_200),
        ("www.baidu.com", "A", "direct", "system", true, &["110.242.68.66"], "NOERROR", 9, 6_300),
        ("cdn.jsdelivr.net", "A", "rule", "https://doh.pub/dns-query", false, &["151.101.1.229"], "NOERROR", 27, 7_100),
        ("store.steampowered.com", "A", "rule", "https://dns.alidns.com/dns-query", false, &["23.45.78.90"], "NOERROR", 44, 8_400),
        ("time.apple.com", "A", "app", "system", true, &["17.253.16.125"], "NOERROR", 4, 9_200),
        ("raw.githubusercontent.com", "A", "rule", "https://dns.alidns.com/dns-query", false, &[], "SERVFAIL", 2_000, 10_100),
        ("api.github.com", "A", "rule", "https://doh.pub/dns-query", false, &["140.82.121.5"], "NOERROR", 22, 11_300),
    ];
    let dns_entries: VecDeque<DnsEntry> = dns_defs
        .iter()
        .map(|(domain, qtype, initiator, upstream, cached, answers, rcode, delay, ago)| DnsEntry {
            id: now_ms as u64 - *ago as u64,
            domain: (*domain).to_string(),
            qtype: (*qtype).to_string(),
            initiator: (*initiator).to_string(),
            upstream: Some((*upstream).to_string()),
            cached: *cached,
            answers: answers.iter().map(|a| (*a).to_string()).collect(),
            rcode: Some((*rcode).to_string()),
            error: if *rcode == "SERVFAIL" {
                Some("upstream timeout".into())
            } else {
                None
            },
            delay: *delay,
            time: now_ms - ago,
        })
        .collect();

    EngineSnapshot {
        core_running: true,
        core_via_helper: false,
        connected: true,
        applying: false,
        core: Some(CoreHello {
            version: "1.0.0".into(),
            platform: "linux x86_64".into(),
            engine: "concord".into(),
            protocol: 1,
        }),
        engine: EngineStatus {
            state: EngineState::Running,
            kind: Some("mixed".into()),
            faults: Vec::new(),
        },
        general: Some(general),
        traffic,
        traffic_history,
        proxy_groups: ProxyGroups {
            order,
            groups,
            nodes,
        },
        proxy_states,
        connections,
        conn_stats,
        logs,
        dns_entries,
        outbound_ip: Some(OutboundIpInfo {
            ip: "203.0.113.42".into(),
            url: "https://api.ip.sb/ip".into(),
            delay_ms: 356,
            chains: vec!["香港 01 · AnyTLS".into(), "节点选择".into()],
        }),
        outbound_probing: false,
        outbound_probe_error: None,
        warnings: Vec::new(),
        notices: VecDeque::new(),
        testing: BTreeSet::new(),
        profile_rev: 1,
        last_seen: Some(now_ms),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tour_parses_and_has_screenshots() {
        let steps = parse_script(BUILTIN_TOUR);
        assert!(matches!(steps.first(), Some(DemoStep::Synthetic)));
        assert!(matches!(steps.last(), Some(DemoStep::Quit)));
        let shots: Vec<&String> = steps
            .iter()
            .filter_map(|s| match s {
                DemoStep::Shot(n) => Some(n),
                _ => None,
            })
            .collect();
        assert_eq!(shots.len(), 7);
        assert_eq!(shots[0], "01-dashboard.png");
    }

    #[test]
    fn script_parser_variants() {
        let steps = parse_script(
            r#"
            # comment
            live
            page proxies
            mode global
            select-proxy 节点选择 | 香港 01
            edit-profile 42
            add-profile file
            toast success 连接成功
            wait 250
            wait-connected 3000
            frames 3
            shot my shot!
            "unknown-command"
        "#,
        );
        assert_eq!(steps[0], DemoStep::Live);
        assert_eq!(steps[1], DemoStep::Page(Page::Proxies));
        assert_eq!(steps[2], DemoStep::Mode(CoreMode::Global));
        assert_eq!(
            steps[3],
            DemoStep::SelectProxy {
                group: "节点选择".into(),
                proxy: "香港 01".into()
            }
        );
        assert_eq!(steps[4], DemoStep::EditProfile(Some(42)));
        assert_eq!(steps[5], DemoStep::AddProfile("file".into()));
        assert_eq!(
            steps[6],
            DemoStep::Toast {
                level: NoticeLevel::Success,
                text: "连接成功".into()
            }
        );
        // 11 parsed steps (the unknown command is skipped).
        assert_eq!(steps.len(), 11);
        assert_eq!(steps[10], DemoStep::Shot("my-shot-.png".into()));
    }

    #[test]
    fn fixture_is_rich_and_consistent() {
        let now = 1_700_000_000_000i64;
        let snap = synthetic_snapshot(now);
        assert!(snap.connected && snap.core_running);
        assert_eq!(snap.proxy_groups.order.len(), 5);
        assert_eq!(snap.proxy_groups.groups.len(), 5);
        assert_eq!(snap.proxy_groups.nodes.len(), 17);
        assert_eq!(snap.proxy_states.len(), 17);
        assert!(snap.connections.len() >= 8);
        assert!(snap.logs.len() >= 20);
        assert!(snap.dns_entries.len() >= 8);
        assert!(snap.outbound_ip.is_some());
        assert_eq!(snap.traffic_history.len(), 90);
        // Every connection chain resolves to a known proxy/node.
        let known: BTreeSet<&str> = snap
            .proxy_groups
            .groups
            .iter()
            .map(|g| g.name.as_str())
            .chain(snap.proxy_groups.nodes.iter().map(|n| n.name.as_str()))
            .chain(["DIRECT", "REJECT"])
            .collect();
        for c in &snap.connections {
            for chain in &c.chains {
                assert!(known.contains(chain.as_str()), "unknown chain {chain}");
            }
        }
        // The fixture is deterministic.
        let other = synthetic_snapshot(now);
        assert_eq!(snap.proxy_groups.nodes.len(), other.proxy_groups.nodes.len());
        assert_eq!(snap.logs.len(), other.logs.len());
    }
}
