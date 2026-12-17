//! Shared domain models for FlClash RS.
//!
//! Everything that crosses the core <-> GUI boundary lives here. Types that
//! mirror the Concord JSON-RPC schema use `camelCase` field names and liberal
//! `#[serde(default)]` attributes so that new optional fields never break
//! parsing.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

// ---------------------------------------------------------------------------
// App settings
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    #[default]
    Zh,
    En,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    System,
    Light,
    Dark,
}

/// Seed-based Material colour scheme style.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ColorStyle {
    #[default]
    Vivid,
    Tinted,
    Soft,
    Monochrome,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ProxiesDisplay {
    #[default]
    List,
    Grid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ProxiesSort {
    #[default]
    Default,
    Delay,
    Name,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ProxiesLayout {
    Loose,
    #[default]
    Standard,
    Tight,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum CoreMode {
    #[default]
    Rule,
    Global,
    Direct,
}

impl CoreMode {
    pub fn as_str(self) -> &'static str {
        match self {
            CoreMode::Rule => "rule",
            CoreMode::Global => "global",
            CoreMode::Direct => "direct",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Debug,
    #[default]
    Info,
    Warning,
    Error,
    Silent,
    #[serde(other)]
    Unknown,
}

impl LogLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            LogLevel::Debug => "debug",
            LogLevel::Info => "info",
            LogLevel::Warning => "warning",
            LogLevel::Error => "error",
            LogLevel::Silent => "silent",
            LogLevel::Unknown => "info",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum FindProcessMode {
    Always,
    #[default]
    Strict,
    Off,
}

impl FindProcessMode {
    pub fn as_str(self) -> &'static str {
        match self {
            FindProcessMode::Always => "always",
            FindProcessMode::Strict => "strict",
            FindProcessMode::Off => "off",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum TunStack {
    System,
    Gvisor,
    #[default]
    Mixed,
}

impl TunStack {
    pub fn as_str(self) -> &'static str {
        match self {
            TunStack::System => "system",
            TunStack::Gvisor => "gvisor",
            TunStack::Mixed => "mixed",
        }
    }
}

/// Persisted application settings. Stored as a single JSON blob in our SQLite
/// store. All fields have defaults; unknown fields are ignored.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct AppSettings {
    // ---- appearance ----
    pub locale: Lang,
    pub theme_mode: ThemeMode,
    pub color_style: ColorStyle,
    /// Seed colour as 0xRRGGBB.
    pub primary_color: u32,
    pub pure_black: bool,
    pub filled_prefix_icons: bool,
    // ---- proxy page style ----
    pub proxies_display: ProxiesDisplay,
    pub proxies_sort: ProxiesSort,
    pub proxies_layout: ProxiesLayout,
    pub hide_timeout_proxies: bool,
    // ---- app behaviour ----
    pub auto_launch: bool,
    pub silent_launch: bool,
    /// Start the engine automatically when the application launches.
    pub auto_run: bool,
    /// Closing the window keeps the app in the tray.
    pub minimize_on_exit: bool,
    /// Enable the system (GNOME) proxy while the engine is running.
    pub system_proxy: bool,
    /// Show the exit IP address on the dashboard.
    pub dashboard_exit_address: bool,
    // ---- engine / network ----
    pub mixed_port: u16,
    pub allow_lan: bool,
    pub bind_address: String,
    pub ipv6: bool,
    pub mode: CoreMode,
    pub log_level: LogLevel,
    pub find_process_mode: FindProcessMode,
    pub unified_delay: bool,
    pub tcp_concurrent: bool,
    /// Delay test URL used for "test all".
    pub delay_test_url: String,
    /// Per-proxy test timeout; `0` means the core default.
    pub delay_test_timeout_ms: u64,
    // ---- TUN ----
    pub tun_enable: bool,
    pub tun_stack: TunStack,
    pub tun_auto_route: bool,
    pub tun_auto_detect_interface: bool,
    pub tun_strict_route: bool,
    pub tun_dns_hijack: bool,
    pub tun_mtu: u32,
    /// Override the profile's `dns` section with our own fake-ip configuration.
    pub dns_override: bool,
    // ---- state ----
    pub current_profile_id: Option<i64>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            locale: Lang::Zh,
            theme_mode: ThemeMode::System,
            color_style: ColorStyle::Vivid,
            primary_color: 0xF04D13,
            pure_black: false,
            filled_prefix_icons: false,
            proxies_display: ProxiesDisplay::List,
            proxies_sort: ProxiesSort::Default,
            proxies_layout: ProxiesLayout::Standard,
            hide_timeout_proxies: false,
            auto_launch: false,
            silent_launch: false,
            auto_run: true,
            minimize_on_exit: true,
            system_proxy: false,
            dashboard_exit_address: true,
            mixed_port: 7890,
            allow_lan: false,
            bind_address: "*".to_string(),
            ipv6: false,
            mode: CoreMode::Rule,
            log_level: LogLevel::Info,
            find_process_mode: FindProcessMode::Strict,
            unified_delay: true,
            tcp_concurrent: true,
            delay_test_url: "https://www.gstatic.com/generate_204".to_string(),
            delay_test_timeout_ms: 5000,
            tun_enable: false,
            tun_stack: TunStack::Mixed,
            tun_auto_route: true,
            tun_auto_detect_interface: true,
            tun_strict_route: false,
            tun_dns_hijack: true,
            tun_mtu: 9000,
            dns_override: false,
            current_profile_id: None,
        }
    }
}

/// Preset seed colours shown in the appearance settings (from FlClash's
/// palette).
pub const COLOR_PRESETS: [u32; 8] = [
    0xF04D13, 0x007AFF, 0xCB30E0, 0xFF2D55, 0xFF383C, 0xFF8D28, 0xFFCC00, 0x34C759,
];

// ---------------------------------------------------------------------------
// Profiles
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ProfileType {
    File,
    Url,
    #[default]
    Custom,
}

impl ProfileType {
    pub fn as_str(self) -> &'static str {
        match self {
            ProfileType::File => "file",
            ProfileType::Url => "url",
            ProfileType::Custom => "custom",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SubscriptionInfo {
    pub upload: u64,
    pub download: u64,
    pub total: u64,
    /// Unix seconds; `0` when the subscription never expires.
    pub expire: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Profile {
    pub id: i64,
    pub label: String,
    pub kind: ProfileType,
    pub url: String,
    /// Unix seconds of the last successful update/write.
    pub last_update: i64,
    pub auto_update: bool,
    pub auto_update_interval_ms: u64,
    /// Group name -> selected proxy name.
    pub selected_map: BTreeMap<String, String>,
    pub unfold_set: Vec<String>,
    pub subscription_info: Option<SubscriptionInfo>,
    pub age_secret_key: Option<String>,
    pub trust_inbounds: bool,
    pub order: i64,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            id: 0,
            label: String::new(),
            kind: ProfileType::Custom,
            url: String::new(),
            last_update: 0,
            auto_update: false,
            auto_update_interval_ms: 86_400_000,
            selected_map: BTreeMap::new(),
            unfold_set: Vec::new(),
            subscription_info: None,
            age_secret_key: None,
            trust_inbounds: false,
            order: 0,
        }
    }
}

impl Profile {
    pub fn new_url(label: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            kind: ProfileType::Url,
            label: label.into(),
            url: url.into(),
            auto_update: true,
            ..Default::default()
        }
    }

    pub fn new_custom(label: impl Into<String>, content: impl Into<String>) -> Self {
        // The YAML body is written to the profile file by the profile helpers;
        // the model only keeps metadata.
        let _ = content.into();
        Self {
            kind: ProfileType::Custom,
            label: label.into(),
            // Custom profiles keep their YAML in the same profile file; `url`
            // is unused. `last_update` marks a successful write.
            last_update: now_secs(),
            ..Default::default()
        }
    }

    pub fn is_url(&self) -> bool {
        self.kind == ProfileType::Url
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ImportReport {
    pub profiles_imported: usize,
    pub settings_imported: bool,
    pub geo_ready: bool,
    pub warnings: Vec<String>,
}

// ---------------------------------------------------------------------------
// Core engine types (mirrors of the Concord JSON-RPC schema)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CoreHello {
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub platform: String,
    #[serde(default)]
    pub engine: String,
    #[serde(default)]
    pub protocol: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum EngineState {
    #[default]
    Created,
    Initialized,
    Configured,
    Running,
    Failed,
}

impl EngineState {
    pub fn as_str(self) -> &'static str {
        match self {
            EngineState::Created => "created",
            EngineState::Initialized => "initialized",
            EngineState::Configured => "configured",
            EngineState::Running => "running",
            EngineState::Failed => "failed",
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct EngineStatus {
    pub state: EngineState,
    pub kind: Option<String>,
    pub faults: Vec<String>,
}

impl EngineStatus {
    pub fn is_running(&self) -> bool {
        self.state == EngineState::Running
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct Traffic {
    /// Bytes per second.
    pub up: u64,
    pub down: u64,
    pub total_up: u64,
    pub total_down: u64,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct TrafficPoint {
    pub time: i64,
    pub up: u64,
    pub down: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct GroupInfo {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub now: Option<String>,
    pub all: Option<Vec<String>>,
    pub test_url: Option<String>,
    /// Preferred/expected proxy for url-test/fallback groups (rendered as a
    /// "推荐" badge).
    pub expected_status: Option<String>,
    /// Pinned proxy for the group (rendered as a pin badge).
    pub fixed: Option<String>,
    pub hidden: bool,
    pub icon: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct NodeInfo {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub provider: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ProxyGroups {
    pub order: Vec<String>,
    pub groups: Vec<GroupInfo>,
    pub nodes: Vec<NodeInfo>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct DelayRecord {
    /// Unix milliseconds.
    pub time: i64,
    /// Milliseconds; `0` means the test failed.
    pub delay: i64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ProxyState {
    pub name: String,
    pub udp: bool,
    pub alive: bool,
    pub history: Vec<DelayRecord>,
}

/// UI-friendly delay classification for a proxy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DelayStatus {
    Untested,
    Ok(i64),
    Timeout,
    Failed,
}

impl ProxyState {
    /// Latest recorded delay, if any.
    pub fn last_delay(&self) -> Option<i64> {
        self.history.last().map(|r| r.delay)
    }

    pub fn delay_status(&self) -> DelayStatus {
        match self.last_delay() {
            None => DelayStatus::Untested,
            Some(0) => DelayStatus::Failed,
            Some(d) if d < 0 => DelayStatus::Timeout,
            Some(d) => DelayStatus::Ok(d),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ConnectionInfo {
    pub id: u64,
    /// Unix milliseconds.
    pub start: i64,
    pub network: String,
    pub source_ip: String,
    pub source_port: Option<u16>,
    pub destination_ip: Option<String>,
    pub destination_port: Option<u16>,
    pub host: Option<String>,
    pub sniff_host: Option<String>,
    pub inbound_type: String,
    pub inbound_ip: Option<String>,
    pub inbound_port: Option<u16>,
    pub inbound_name: Option<String>,
    pub inbound_user: Option<String>,
    pub dns_mode: Option<String>,
    pub uid: Option<u32>,
    pub process: Option<String>,
    pub process_path: Option<String>,
    pub remote_destination: Option<String>,
    pub source_geo_ip: Option<String>,
    pub destination_geo_ip: Option<String>,
    pub source_asn: Option<String>,
    pub destination_asn: Option<String>,
    pub rematch_name: Option<String>,
    pub special_rules: Vec<String>,
    pub special_proxy: Option<String>,
    pub mitm: bool,
    pub mitm_refused: bool,
    /// Chain of outbound names; the exit node comes first.
    pub chains: Vec<String>,
    pub provider_chains: Vec<Vec<String>>,
    pub rule: String,
    pub rule_payload: String,
    pub rule_index: Option<i64>,
    pub upload: u64,
    pub download: u64,
    pub failure: Option<String>,
    pub timing: Option<serde_json::Value>,
    pub dns_queries: Vec<u64>,
}

impl ConnectionInfo {
    /// Best display name for the destination.
    pub fn destination(&self) -> String {
        let host = self
            .host
            .clone()
            .or_else(|| self.sniff_host.clone())
            .or_else(|| self.destination_ip.clone())
            .unwrap_or_default();
        match self.destination_port {
            Some(port) if !host.contains(':') => format!("{host}:{port}"),
            _ => host,
        }
    }

    /// Process display name (file name of `process_path` if available).
    pub fn process_name(&self) -> Option<String> {
        if let Some(p) = &self.process {
            if !p.is_empty() {
                return Some(p.clone());
            }
        }
        let path = self.process_path.as_deref()?;
        let name = path.rsplit('/').next().unwrap_or(path);
        (!name.is_empty()).then(|| name.to_string())
    }

    /// Total bytes for this connection.
    pub fn total_bytes(&self) -> u64 {
        self.upload.saturating_add(self.download)
    }

    /// Elapsed seconds since `start` (or supplied now).
    pub fn duration_secs(&self, now_ms: i64) -> i64 {
        ((now_ms - self.start).max(0)) / 1000
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ConnectionStats {
    pub open: u64,
    pub udp_flows: u64,
    pub nat_slots: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LogEntry {
    pub level: LogLevel,
    /// Unix milliseconds.
    pub time: i64,
    pub text: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct DnsEntry {
    pub id: u64,
    pub domain: String,
    #[serde(rename = "type")]
    pub qtype: String,
    /// app | rule | direct | proxy | other
    pub initiator: String,
    pub upstream: Option<String>,
    pub cached: bool,
    pub answers: Vec<String>,
    pub rcode: Option<String>,
    pub error: Option<String>,
    /// Milliseconds.
    pub delay: i64,
    /// Unix milliseconds.
    pub time: i64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Warning {
    pub level: String,
    pub code: Option<String>,
    pub path: String,
    pub message: String,
    pub key: Option<String>,
    pub subject: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct OutboundIpInfo {
    pub ip: String,
    pub url: String,
    pub delay_ms: i64,
    pub chains: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum NoticeLevel {
    #[default]
    Info,
    Success,
    Warning,
    Error,
}

/// A user-facing message produced by the engine (toasts in the GUI).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Notice {
    /// Strictly increasing sequence number; the GUI shows notices it has not
    /// seen yet.
    pub seq: u64,
    /// Unix milliseconds.
    pub time: i64,
    pub level: NoticeLevel,
    pub text: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct GeneralState {
    pub seq: u64,
    pub port: u16,
    pub socks_port: u16,
    #[serde(rename = "mixedPort")]
    pub mixed_port: u16,
    pub allow_lan: bool,
    pub bind_address: String,
    pub mode: CoreMode,
    pub log_level: LogLevel,
    pub ipv6: bool,
    pub unified_delay: bool,
    pub tcp_concurrent: bool,
    pub find_process_mode: FindProcessMode,
    pub selections: BTreeMap<String, String>,
}

/// Live snapshot of everything the core reports. Updated by the engine's
/// background watchers; the GUI reads it every frame.
#[derive(Clone, Debug, Default)]
pub struct EngineSnapshot {
    /// Core subprocess is alive.
    pub core_running: bool,
    /// The running core was started through the privileged helper (TUN).
    /// Lets the GUI tell a helper-managed core apart from a direct child when
    /// the helper becomes usable while the app is already running.
    pub core_via_helper: bool,
    /// IPC session established (handshake done).
    pub connected: bool,
    /// An apply/start request is in flight. The GUI renders this as
    /// "connecting"; `connected` alone only means a session exists (e.g. after
    /// a mode patch or a delay test), which must not look like connecting.
    pub applying: bool,
    pub core: Option<CoreHello>,
    pub engine: EngineStatus,
    pub general: Option<GeneralState>,
    pub traffic: Traffic,
    /// Rolling traffic samples for the dashboard chart.
    pub traffic_history: VecDeque<TrafficPoint>,
    pub proxy_groups: ProxyGroups,
    pub proxy_states: BTreeMap<String, ProxyState>,
    /// Active connections, newest first.
    pub connections: Vec<ConnectionInfo>,
    pub conn_stats: ConnectionStats,
    /// Bounded ring of core logs.
    pub logs: VecDeque<LogEntry>,
    /// Bounded ring of DNS queries.
    pub dns_entries: VecDeque<DnsEntry>,
    pub outbound_ip: Option<OutboundIpInfo>,
    /// An outbound IP probe is currently in flight.
    pub outbound_probing: bool,
    /// Reason the last outbound IP probe failed; cleared when a new probe
    /// starts or succeeds.
    pub outbound_probe_error: Option<String>,
    pub warnings: Vec<Warning>,
    /// User-facing notices (toasts); the GUI shows entries whose `seq` is
    /// greater than the last one it displayed.
    pub notices: VecDeque<Notice>,
    /// Proxies currently being delay-tested.
    pub testing: BTreeSet<String>,
    /// Bumped whenever profiles in the store change (add/update/delete), so
    /// the GUI knows to reload its profile list.
    pub profile_rev: u64,
    /// Unix milliseconds of the last core heartbeat / traffic sample.
    pub last_seen: Option<i64>,
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

pub fn now_secs() -> i64 {
    chrono::Utc::now().timestamp()
}

pub fn now_millis() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_roundtrip_and_defaults() {
        let s = AppSettings::default();
        let json = serde_json::to_string(&s).unwrap();
        let back: AppSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(s, back);
        // Unknown fields and missing fields are tolerated.
        let partial: AppSettings =
            serde_json::from_str(r#"{"mixedPort": 7999, "futureField": true}"#).unwrap();
        assert_eq!(partial.mixed_port, 7999);
        assert_eq!(partial.locale, Lang::Zh);
    }

    #[test]
    fn profile_roundtrip() {
        let mut p = Profile::new_url("Sub", "https://example.com/sub");
        p.selected_map.insert("PROXY".into(), "HK 01".into());
        let json = serde_json::to_string(&p).unwrap();
        let back: Profile = serde_json::from_str(&json).unwrap();
        assert_eq!(p, back);
    }

    #[test]
    fn connection_helpers() {
        let c = ConnectionInfo {
            host: Some("example.com".into()),
            destination_port: Some(443),
            process_path: Some("/usr/bin/curl".into()),
            upload: 10,
            download: 20,
            start: 1_000,
            ..Default::default()
        };
        assert_eq!(c.destination(), "example.com:443");
        assert_eq!(c.process_name().as_deref(), Some("curl"));
        assert_eq!(c.total_bytes(), 30);
        assert_eq!(c.duration_secs(4_500), 3);
    }

    #[test]
    fn proxy_delay_status() {
        let mut s = ProxyState::default();
        assert_eq!(s.delay_status(), DelayStatus::Untested);
        s.history.push(DelayRecord { time: 1, delay: 42 });
        assert_eq!(s.delay_status(), DelayStatus::Ok(42));
        s.history.push(DelayRecord { time: 2, delay: 0 });
        assert_eq!(s.delay_status(), DelayStatus::Failed);
    }
}
