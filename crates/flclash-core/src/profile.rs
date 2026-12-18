//! Profile config building and subscription/profile helpers.
//!
//! Owner: core-data (B). Implements `docs/CONTRACTS.md` §4.2:
//!
//! * [`ConfigBuilder::build`] merges a profile's YAML with the app-level engine
//!   overrides (ports, mode, TUN, DNS, ...) into the single `config.yaml` that
//!   is handed to the Concord core.
//! * [`fetch_subscription`] and the header/filename/body helpers talk to
//!   subscription providers.
//! * [`prepare_profile_file`] mirrors FlClash's `Controller.validateProfile`
//!   flow: decrypt age-armored profiles in place, validate through
//!   `config.validate`, and convert share-link lists through
//!   `convert.subscription` into a `{proxies: [...]}` YAML document.
//! * The `add_*` / `refresh_*` / `save_*` helpers combine the above with the
//!   [`Store`] and the per-profile files under `paths.profiles_dir`.
//!
//! ## Core path scoping
//!
//! The embedded Concord core only reads files *inside its home directory*
//! (`paths.home_dir`) when the process runs elevated (root / TUN mode); an
//! unprivileged core reads arbitrary paths. To behave identically in both
//! modes every RPC that takes a profile path is given a staged copy under
//! `paths.home_dir/temp/` (falling back to the system temp dir, which only
//! happens for an unprivileged core), and transformed content is written back
//! to the real profile file by us.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine as _;
use flate2::read::{MultiGzDecoder, ZlibDecoder};
use serde_json::{json, Value};
use serde_yaml::{Mapping, Value as Yaml};

use crate::error::{CoreError, Result};
use crate::ipc::CoreApi;
use crate::model::*;
use crate::paths::Paths;
use crate::store::Store;

/// Fallback user agent when the settings carry none.
pub const DEFAULT_USER_AGENT: &str = "clash-verge/v2.4.2";

/// Per-subscription HTTP timeout.
const SUBSCRIPTION_TIMEOUT: Duration = Duration::from_secs(20);
/// Maximum number of redirects followed for a subscription URL.
const MAX_REDIRECTS: usize = 10;
/// Upper bound for decompressed subscription bodies (mirrors FlClash).
const MAX_DECOMPRESSED: usize = 128 * 1024 * 1024;
/// Prefix mihomo's age decryption looks for (FlClash `common/file.dart`).
const AGE_ARMOR_HEADER: &[u8] = b"-----BEGIN AGE ENCRYPTED FILE-----";
/// Interface name used for the TUN device (matches FlClash's default).
const TUN_DEVICE: &str = "FlClash";
/// Local DNS listener for the override DNS block.
const DNS_LISTEN: &str = "127.0.0.1:1053";
/// Fake-IP range used by the override DNS block.
const FAKE_IP_RANGE: &str = "198.18.0.0/16";
/// Private routes excluded from TUN auto-route (FlClash `clash_config.dart`).
const PRIVATE_ROUTE_ADDRESS: [&str; 11] = [
    "0.0.0.0/8",
    "10.0.0.0/8",
    "127.0.0.0/8",
    "169.254.0.0/16",
    "172.16.0.0/12",
    "192.168.0.0/16",
    "224.0.0.0/4",
    "255.255.255.255/32",
    "fc00::/7",
    "fe80::/10",
    "ff00::/8",
];
/// Hosts of a public DNS service that has shut down. DNS.SB stopped serving
/// and its names now resolve to `127.0.0.1` / `::1`, so a profile whose DNS
/// `fallback` still lists one makes the core dial `127.0.0.1:443` on every
/// fallback query and log a `dial DIRECT ... Connection refused` warning each
/// time. The DNS server lists that the app keeps from the profile drop these.
const DEAD_DNS_HOSTS: [&str; 2] = ["dns.sb", "doh.sb"];
const DEAD_DNS_SUFFIXES: [&str; 2] = [".dns.sb", ".doh.sb"];
/// DNS keys that hold a list of upstream servers.
const DNS_UPSTREAM_KEYS: [&str; 5] = [
    "nameserver",
    "fallback",
    "default-nameserver",
    "proxy-server-nameserver",
    "direct-nameserver",
];

/// Errors raised while validating a profile: the message is the first issue
/// reported by the core (`config.validate`) and is safe to show to the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileIssue(pub String);

impl std::fmt::Display for ProfileIssue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ProfileIssue {}

impl From<ProfileIssue> for CoreError {
    fn from(issue: ProfileIssue) -> Self {
        CoreError::InvalidConfig(issue.0)
    }
}

// ---------------------------------------------------------------------------
// Config building
// ---------------------------------------------------------------------------

/// Builds the merged Concord configuration from the app settings and a
/// profile's YAML.
pub struct ConfigBuilder;

impl ConfigBuilder {
    /// Merge `settings` over `profile_yaml`.
    ///
    /// The profile's `proxies`, `proxy-groups`, `rules`, `rule-providers`,
    /// `hosts` and any other sections are preserved; the engine-owned keys
    /// listed in the contract are overridden from the settings.
    pub fn build(settings: &AppSettings, profile_yaml: &str) -> Result<String> {
        let document: Yaml = serde_yaml::from_str(profile_yaml)?;
        let mapping = document.as_mapping().ok_or_else(|| {
            CoreError::InvalidConfig("profile must be a YAML mapping".to_string())
        })?;
        let mut config = mapping.clone();
        apply_settings(&mut config, settings);
        let merged = serde_yaml::to_string(&config)?;
        Ok(merged)
    }
}

/// Backwards-compatible free-function alias for [`ConfigBuilder::build`].
pub fn build_config(settings: &AppSettings, profile_yaml: &str) -> Result<String> {
    ConfigBuilder::build(settings, profile_yaml)
}

/// Parses a profile's `proxies` and `proxy-groups` sections into the same
/// [`ProxyGroups`] shape the core reports over `proxy.watch`, so the GUI can
/// list the profile's groups and nodes while the engine is stopped and let
/// the user pick a node before clicking connect.
///
/// `selected_map` is the profile's persisted selection (`group -> node`). A
/// `select` group without a stored pick falls back to its first member, which
/// is what the core selects when `config.apply` runs with that map.
pub fn preview_proxy_groups(
    profile_yaml: &str,
    selected_map: &BTreeMap<String, String>,
) -> Result<ProxyGroups> {
    let document: Yaml = serde_yaml::from_str(profile_yaml)?;
    let mapping = document.as_mapping().ok_or_else(|| {
        CoreError::InvalidConfig("profile must be a YAML mapping".to_string())
    })?;

    let mut nodes = Vec::new();
    if let Some(items) = mapping.get(&key("proxies")).and_then(Yaml::as_sequence) {
        for item in items {
            let Some(name) = item.get("name").and_then(Yaml::as_str) else {
                continue;
            };
            let kind = item
                .get("type")
                .and_then(Yaml::as_str)
                .unwrap_or("")
                .to_string();
            nodes.push(NodeInfo {
                name: name.to_string(),
                kind,
                provider: None,
            });
        }
    }

    let mut groups = Vec::new();
    let mut order = Vec::new();
    if let Some(items) = mapping
        .get(&key("proxy-groups"))
        .and_then(Yaml::as_sequence)
    {
        for item in items {
            let Some(name) = item.get("name").and_then(Yaml::as_str) else {
                continue;
            };
            let kind = item
                .get("type")
                .and_then(Yaml::as_str)
                .unwrap_or("")
                .to_string();
            let all: Vec<String> = item
                .get("proxies")
                .and_then(Yaml::as_sequence)
                .map(|members| {
                    members
                        .iter()
                        .filter_map(Yaml::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let now = selected_map.get(name).cloned().or_else(|| {
                if kind == "select" {
                    all.first().cloned()
                } else {
                    None
                }
            });
            order.push(name.to_string());
            groups.push(GroupInfo {
                name: name.to_string(),
                kind,
                now,
                all: (!all.is_empty()).then_some(all),
                test_url: item.get("url").and_then(Yaml::as_str).map(str::to_string),
                expected_status: None,
                fixed: None,
                hidden: item
                    .get("hidden")
                    .and_then(Yaml::as_bool)
                    .unwrap_or(false),
                icon: item.get("icon").and_then(Yaml::as_str).map(str::to_string),
            });
        }
    }

    Ok(ProxyGroups {
        order,
        groups,
        nodes,
    })
}

fn key(name: &str) -> Yaml {
    Yaml::String(name.to_string())
}

fn insert(mapping: &mut Mapping, name: &str, value: Yaml) {
    mapping.insert(key(name), value);
}

fn insert_str(mapping: &mut Mapping, name: &str, value: &str) {
    insert(mapping, name, Yaml::String(value.to_string()));
}

fn insert_bool(mapping: &mut Mapping, name: &str, value: bool) {
    insert(mapping, name, Yaml::Bool(value));
}

fn insert_u64(mapping: &mut Mapping, name: &str, value: u64) {
    insert(mapping, name, Yaml::Number(value.into()));
}

fn text_list(items: &[&str]) -> Yaml {
    Yaml::Sequence(
        items
            .iter()
            .map(|item| Yaml::String((*item).to_string()))
            .collect(),
    )
}

/// Extracts the host part of a DNS upstream entry, stripping the scheme, path,
/// userinfo and port. Returns `None` when the entry carries no host.
fn dns_upstream_host(entry: &str) -> Option<String> {
    let rest = entry.split_once("://").map_or(entry, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    let host = if let Some(bracketed) = authority.strip_prefix('[') {
        bracketed.split(']').next().unwrap_or("")
    } else if authority.matches(':').count() > 1 {
        // A bare IPv6 literal such as `::1` carries no port.
        authority
    } else {
        authority.split(':').next().unwrap_or("")
    };
    let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
    (!host.is_empty()).then_some(host)
}

/// Returns whether `entry` points at a DNS service that has shut down.
fn is_dead_dns_upstream(entry: &str) -> bool {
    let Some(host) = dns_upstream_host(entry) else {
        return false;
    };
    DEAD_DNS_HOSTS.contains(&host.as_str())
        || DEAD_DNS_SUFFIXES
            .iter()
            .any(|suffix| host.ends_with(suffix))
}

/// Drops dead DNS upstream entries from the profile's `dns` server lists and
/// returns the dropped entries.
fn prune_dead_dns_upstreams(config: &mut Mapping) -> Vec<String> {
    let mut dropped = Vec::new();
    let Some(Yaml::Mapping(dns)) = config.get_mut("dns") else {
        return dropped;
    };
    for field in DNS_UPSTREAM_KEYS {
        let Some(Yaml::Sequence(items)) = dns.get_mut(field) else {
            continue;
        };
        items.retain(|item| match item.as_str() {
            Some(entry) if is_dead_dns_upstream(entry) => {
                dropped.push(entry.to_string());
                false
            }
            _ => true,
        });
    }
    dropped
}

/// Lists the dead DNS upstream entries a profile still carries, so the engine
/// can tell the user they were ignored. Parses the YAML without mutating it.
pub fn ignored_dns_upstreams(profile_yaml: &str) -> Vec<String> {
    let Ok(document) = serde_yaml::from_str::<Yaml>(profile_yaml) else {
        return Vec::new();
    };
    let Some(mapping) = document.as_mapping() else {
        return Vec::new();
    };
    let Some(Yaml::Mapping(dns)) = mapping.get("dns") else {
        return Vec::new();
    };
    let mut entries: Vec<String> = Vec::new();
    for field in DNS_UPSTREAM_KEYS {
        let Some(Yaml::Sequence(items)) = dns.get(field) else {
            continue;
        };
        for item in items {
            if let Some(entry) = item.as_str() {
                if is_dead_dns_upstream(entry) && !entries.iter().any(|e| e == entry) {
                    entries.push(entry.to_string());
                }
            }
        }
    }
    entries
}

/// Overwrite the engine-owned keys of `config` with the values from `settings`.
fn apply_settings(config: &mut Mapping, settings: &AppSettings) {
    // Inbounds: only the mixed port is enabled; the other listeners stay off.
    insert_u64(config, "mixed-port", settings.mixed_port as u64);
    for port_key in ["port", "socks-port", "redir-port", "tproxy-port"] {
        insert_u64(config, port_key, 0);
    }
    insert_bool(config, "allow-lan", settings.allow_lan);
    insert_str(config, "bind-address", &settings.bind_address);
    insert_bool(config, "ipv6", settings.ipv6);
    insert_str(config, "mode", settings.mode.as_str());
    insert_str(config, "log-level", settings.log_level.as_str());
    insert_str(
        config,
        "find-process-mode",
        settings.find_process_mode.as_str(),
    );
    insert_bool(config, "unified-delay", settings.unified_delay);
    insert_bool(config, "tcp-concurrent", settings.tcp_concurrent);

    // Never expose the controller: the GUI talks to the core over IPC only.
    insert_str(config, "external-controller", "");
    insert_str(config, "secret", "");
    for controller_key in [
        "external-controller-tls",
        "external-controller-unix",
        "external-controller-pipe",
        "external-ui",
        "external-ui-url",
        "external-ui-name",
    ] {
        insert_str(config, controller_key, "");
    }
    insert(config, "authentication", Yaml::Sequence(Vec::new()));
    insert(config, "skip-auth-prefixes", Yaml::Sequence(Vec::new()));
    insert_bool(config, "geo-auto-update", false);

    apply_tun(config, settings);
    if settings.dns_override {
        insert(config, "dns", build_dns(settings));
    } else {
        for entry in prune_dead_dns_upstreams(config) {
            eprintln!(
                "[profile] ignoring dead DNS upstream {entry}: the service has shut down and its host resolves to a loopback address"
            );
        }
    }

    // Keep the core from persisting selections/fake-IP cache into its home.
    let mut profile = match config.get("profile") {
        Some(Yaml::Mapping(existing)) => existing.clone(),
        _ => Mapping::new(),
    };
    insert_bool(&mut profile, "store-selected", false);
    insert_bool(&mut profile, "store-fake-ip", false);
    insert(config, "profile", Yaml::Mapping(profile));
}

/// Merge the TUN settings. A profile's own `tun` block is only used as a base
/// for route exclusions while TUN is enabled; when it is disabled the core is
/// always told `enable: false` so a profile cannot turn TUN on behind our back.
fn apply_tun(config: &mut Mapping, settings: &AppSettings) {
    if !settings.tun_enable {
        let mut tun = Mapping::new();
        insert_bool(&mut tun, "enable", false);
        insert(config, "tun", Yaml::Mapping(tun));
        return;
    }
    let mut tun = match config.get("tun") {
        Some(Yaml::Mapping(existing)) => existing.clone(),
        _ => Mapping::new(),
    };
    insert_bool(&mut tun, "enable", true);
    insert_str(&mut tun, "device", TUN_DEVICE);
    insert_str(&mut tun, "stack", settings.tun_stack.as_str());
    insert_bool(&mut tun, "auto-route", settings.tun_auto_route);
    insert_bool(
        &mut tun,
        "auto-detect-interface",
        settings.tun_auto_detect_interface,
    );
    insert_bool(&mut tun, "strict-route", settings.tun_strict_route);
    let hijack: Vec<&str> = if settings.tun_dns_hijack {
        vec!["any:53"]
    } else {
        Vec::new()
    };
    insert(&mut tun, "dns-hijack", text_list(&hijack));
    insert_u64(&mut tun, "mtu", settings.tun_mtu as u64);
    if settings.tun_auto_route && !tun.contains_key("route-exclude-address") {
        insert(
            &mut tun,
            "route-exclude-address",
            text_list(&PRIVATE_ROUTE_ADDRESS),
        );
    }
    insert(config, "tun", Yaml::Mapping(tun));
}

/// Sane fake-IP DNS block used when `settings.dns_override` is enabled. Based
/// on FlClash's default DNS settings plus its baseline override keys
/// (`enable`, `enhanced-mode`, `nameserver`).
fn build_dns(settings: &AppSettings) -> Yaml {
    let mut dns = Mapping::new();
    insert_bool(&mut dns, "enable", true);
    insert_str(&mut dns, "listen", DNS_LISTEN);
    insert_str(&mut dns, "enhanced-mode", "fake-ip");
    insert_str(&mut dns, "fake-ip-range", FAKE_IP_RANGE);
    insert_bool(&mut dns, "ipv6", settings.ipv6);
    insert_bool(&mut dns, "use-hosts", true);
    insert_bool(&mut dns, "use-system-hosts", true);
    insert_bool(&mut dns, "respect-rules", false);
    insert(
        &mut dns,
        "default-nameserver",
        text_list(&["114.114.114.114", "223.5.5.5", "8.8.8.8", "1.0.0.1"]),
    );
    insert(
        &mut dns,
        "nameserver",
        text_list(&[
            "https://doh.pub/dns-query",
            "https://dns.alidns.com/dns-query",
        ]),
    );
    insert(&mut dns, "fallback", text_list(&[]));
    Yaml::Mapping(dns)
}

// ---------------------------------------------------------------------------
// Atomic file helpers
// ---------------------------------------------------------------------------

static NEXT_TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn next_seq() -> u64 {
    NEXT_TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
}

/// Atomically replace `path` with `bytes`: write a sibling temp file, fsync
/// it, then rename over the target.
pub(crate) fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    std::fs::create_dir_all(parent)?;
    let stem = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("config");
    let temp = parent.join(format!(".{stem}.tmp-{}-{}", std::process::id(), next_seq()));
    let outcome = (|| -> Result<()> {
        let mut file = std::fs::File::create(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp, path)?;
        Ok(())
    })();
    if outcome.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    outcome
}

/// Atomically write the merged config to `paths.config_path`.
pub fn write_config(paths: &Paths, content: &str) -> Result<()> {
    atomic_write(&paths.config_path, content.as_bytes())
}

/// Atomically write profile `id`'s YAML file under `paths.profiles_dir`.
pub fn write_profile_file(paths: &Paths, id: i64, content: &str) -> Result<()> {
    atomic_write(&paths.profile_file(id), content.as_bytes())
}

// ---------------------------------------------------------------------------
// Subscription fetching and header parsing
// ---------------------------------------------------------------------------

/// Raw result of fetching a subscription URL.
#[derive(Clone, Debug, Default)]
pub struct FetchedSubscription {
    /// Response body bytes (still compressed if the server sent an unlabeled
    /// gzip/base64 payload; run it through [`decompress_unlabeled`]).
    pub bytes: Vec<u8>,
    /// File name advertised by `Content-Disposition`, if any.
    pub filename: Option<String>,
    /// Quota information advertised by `Subscription-Userinfo`, if any.
    pub info: Option<SubscriptionInfo>,
}

impl FetchedSubscription {
    pub fn filename(&self) -> Option<String> {
        self.filename.clone()
    }

    pub fn info(&self) -> Option<SubscriptionInfo> {
        self.info.clone()
    }
}

/// Fetch a subscription URL.
///
/// Uses the first non-empty user agent (fallback [`DEFAULT_USER_AGENT`]) and a
/// 20 second timeout, follows redirects (up to [`MAX_REDIRECTS`]), and sends
/// HTTP Basic credentials if the URL carries `user:pass@`. Response bodies
/// compressed by the server (`Content-Encoding`) are decoded by `reqwest`;
/// unlabeled gzip/zlib/base64 bodies are left to [`decompress_unlabeled`].
pub async fn fetch_subscription(url: &str, user_agents: &[String]) -> Result<FetchedSubscription> {
    let agent = user_agents
        .iter()
        .map(|agent| agent.trim())
        .find(|agent| !agent.is_empty())
        .unwrap_or(DEFAULT_USER_AGENT);

    let mut target = url::Url::parse(url.trim())
        .map_err(|err| CoreError::InvalidConfig(format!("invalid subscription URL: {err}")))?;
    let credentials = if !target.username().is_empty() || target.password().is_some() {
        let user = String::from_utf8_lossy(&percent_decode(target.username())).into_owned();
        let pass =
            String::from_utf8_lossy(&percent_decode(target.password().unwrap_or(""))).into_owned();
        Some((user, pass))
    } else {
        None
    };
    // Credentials are sent as a header, never in the request target.
    let _ = target.set_username("");
    let _ = target.set_password(None);

    let client = reqwest::Client::builder()
        .timeout(SUBSCRIPTION_TIMEOUT)
        .redirect(reqwest::redirect::Policy::limited(MAX_REDIRECTS))
        .user_agent(agent)
        .build()
        .map_err(|err| CoreError::Http(format!("failed to build HTTP client: {err}")))?;

    let mut request = client.get(target);
    if let Some((user, pass)) = credentials {
        request = request.basic_auth(user, Some(pass));
    }
    let response = request
        .send()
        .await
        .map_err(|err| CoreError::Http(format!("subscription request failed: {err}")))?;
    let status = response.status();
    if !status.is_success() {
        return Err(CoreError::Http(format!(
            "subscription request failed: HTTP {}",
            status.as_u16()
        )));
    }
    // Header parsing ignores non-UTF-8 values, as FlClash's http client does
    // when it treats headers as strings.
    let filename = header_value(&response, "content-disposition")
        .and_then(|raw| filename_from_content_disposition(&raw));
    let info = header_value(&response, "subscription-userinfo")
        .and_then(|raw| subscription_info_from_header(&raw));
    let bytes = response
        .bytes()
        .await
        .map_err(|err| CoreError::Http(format!("failed to read subscription body: {err}")))?
        .to_vec();
    Ok(FetchedSubscription {
        bytes,
        filename,
        info,
    })
}

fn header_value(response: &reqwest::Response, name: &str) -> Option<String> {
    response
        .headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
}

/// Parse the `Subscription-Userinfo` header (`upload=..; download=..;
/// total=..; expire=..`) into a [`SubscriptionInfo`]. Returns `None` when the
/// header carries no recognised numeric field.
pub fn subscription_info_from_header(header: &str) -> Option<SubscriptionInfo> {
    let mut info = SubscriptionInfo::default();
    let mut found = false;
    for part in header.split(';') {
        let Some((raw_key, raw_value)) = part.split_once('=') else {
            continue;
        };
        let key = raw_key.trim().to_ascii_lowercase();
        let value = raw_value.trim();
        if value.is_empty() {
            continue;
        }
        match key.as_str() {
            "upload" => {
                if let Some(number) = parse_u64_flexible(value) {
                    info.upload = number;
                    found = true;
                }
            }
            "download" => {
                if let Some(number) = parse_u64_flexible(value) {
                    info.download = number;
                    found = true;
                }
            }
            "total" => {
                if let Some(number) = parse_u64_flexible(value) {
                    info.total = number;
                    found = true;
                }
            }
            "expire" => {
                if let Some(number) = parse_i64_flexible(value) {
                    info.expire = number;
                    found = true;
                }
            }
            _ => {}
        }
    }
    found.then_some(info)
}

fn parse_u64_flexible(value: &str) -> Option<u64> {
    if let Ok(number) = value.parse::<u64>() {
        return Some(number);
    }
    let float = value
        .parse::<f64>()
        .ok()
        .filter(|float| float.is_finite())?;
    if float < 0.0 {
        return None;
    }
    Some(float as u64)
}

fn parse_i64_flexible(value: &str) -> Option<i64> {
    if let Ok(number) = value.parse::<i64>() {
        return Some(number);
    }
    let float = value
        .parse::<f64>()
        .ok()
        .filter(|float| float.is_finite())?;
    Some(float as i64)
}

/// Extract the file name from a `Content-Disposition` header.
///
/// Mirrors FlClash's `getFileNameForDisposition`: RFC 5987 `filename*` wins
/// when it percent-decodes to UTF-8, otherwise the plain `filename` parameter
/// is used. Only the final path component is kept and `.`/`..` are rejected.
pub fn filename_from_content_disposition(header: &str) -> Option<String> {
    let mut plain: Option<String> = None;
    let mut extended: Option<String> = None;
    for (name, value) in disposition_parameters(header) {
        match name.as_str() {
            "filename*" => {
                if let Some(decoded) = decode_rfc5987(&value) {
                    if let Some(clean) = clean_filename(&decoded) {
                        extended = Some(clean);
                    }
                }
            }
            "filename" => {
                if plain.is_none() {
                    plain = clean_filename(&value);
                }
            }
            _ => {}
        }
    }
    extended.or(plain)
}

/// Parse the `key=value` parameters that follow the disposition type.
/// Quoted values may contain `;`, `=` and backslash escapes.
fn disposition_parameters(header: &str) -> Vec<(String, String)> {
    let mut params = Vec::new();
    let Some((_, rest)) = header.split_once(';') else {
        return params;
    };
    let mut chars = rest.chars().peekable();
    loop {
        while let Some(&ch) = chars.peek() {
            if ch == ';' || ch.is_whitespace() {
                chars.next();
            } else {
                break;
            }
        }
        if chars.peek().is_none() {
            break;
        }
        let mut key = String::new();
        while let Some(&ch) = chars.peek() {
            if ch == '=' || ch == ';' {
                break;
            }
            key.push(ch);
            chars.next();
        }
        let key = key.trim().to_ascii_lowercase();
        if chars.peek() != Some(&'=') {
            // A parameter without `=`; skip it and its trailing separator.
            if chars.peek() == Some(&';') {
                chars.next();
            }
            continue;
        }
        chars.next(); // consume '='
        let mut value = String::new();
        while let Some(&ch) = chars.peek() {
            if ch.is_whitespace() {
                // Allow whitespace before the opening quote (e.g. `filename = "x"`).
                let mut lookahead = chars.clone();
                lookahead.next();
                while let Some(&next) = lookahead.peek() {
                    if next.is_whitespace() {
                        lookahead.next();
                    } else {
                        break;
                    }
                }
                if lookahead.peek() == Some(&'"') || value.is_empty() {
                    chars.next();
                    continue;
                }
                break;
            }
            break;
        }
        if chars.peek() == Some(&'"') {
            chars.next(); // opening quote
            while let Some(ch) = chars.next() {
                match ch {
                    '\\' => {
                        if let Some(&escaped) = chars.peek() {
                            value.push(escaped);
                            chars.next();
                        }
                    }
                    '"' => break,
                    other => value.push(other),
                }
            }
            // Ignore anything between the closing quote and the next ';'.
            while let Some(&ch) = chars.peek() {
                if ch == ';' {
                    break;
                }
                chars.next();
            }
        } else {
            while let Some(&ch) = chars.peek() {
                if ch == ';' {
                    break;
                }
                value.push(ch);
                chars.next();
            }
            value = value.trim().to_string();
        }
        if !key.is_empty() {
            params.push((key, value));
        }
        if chars.peek() == Some(&';') {
            chars.next();
        }
    }
    params
}

/// Decode an RFC 5987 value of the form `charset'lang'percent-encoded`.
fn decode_rfc5987(value: &str) -> Option<String> {
    let mut parts = value.splitn(3, '\'');
    let _charset = parts.next()?;
    let _language = parts.next()?;
    let encoded = parts.next()?;
    let bytes = percent_decode(encoded);
    String::from_utf8(bytes).ok()
}

fn percent_decode(input: &str) -> Vec<u8> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let (Some(high), Some(low)) =
                (hex_digit(bytes[index + 1]), hex_digit(bytes[index + 2]))
            {
                out.push((high << 4) | low);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    out
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn clean_filename(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_matches('"').trim();
    let name = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed).trim();
    if name.is_empty() || name == "." || name == ".." {
        return None;
    }
    Some(name.to_string())
}

// ---------------------------------------------------------------------------
// Unlabeled decompression
// ---------------------------------------------------------------------------

fn is_gzip(data: &[u8]) -> bool {
    data.len() >= 2 && data[0] == 0x1f && data[1] == 0x8b
}

fn is_zlib(data: &[u8]) -> bool {
    data.len() >= 2 && data[0] == 0x78 && (((data[0] as u16) << 8) | data[1] as u16) % 31 == 0
}

/// Decompress a subscription body that arrived without an HTTP
/// `Content-Encoding` header.
///
/// Handles, in order: raw gzip, raw zlib, plain UTF-8 profile text, and
/// base64 (standard or URL-safe, padded or not) wrapping either a compressed
/// payload or a plain config / share-link list. Anything unrecognised is
/// returned unchanged so a plain YAML body is never corrupted.
pub fn decompress_unlabeled(data: &[u8]) -> Vec<u8> {
    if is_gzip(data) {
        return gunzip(data).unwrap_or_else(|| data.to_vec());
    }
    if is_zlib(data) {
        return unzlib(data).unwrap_or_else(|| data.to_vec());
    }
    if looks_like_config_text(data) {
        return data.to_vec();
    }
    if let Some(decoded) = try_base64_decode(data) {
        if let Some(payload) = decode_payload(&decoded) {
            return payload;
        }
    }
    data.to_vec()
}

fn decode_payload(decoded: &[u8]) -> Option<Vec<u8>> {
    if is_gzip(decoded) {
        return gunzip(decoded);
    }
    if is_zlib(decoded) {
        return unzlib(decoded);
    }
    if looks_like_config_text(decoded) {
        return Some(decoded.to_vec());
    }
    None
}

fn read_bounded(mut reader: impl Read) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut buffer = [0u8; 32 * 1024];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => return Some(out),
            Ok(read) => {
                if out.len() + read > MAX_DECOMPRESSED {
                    return None;
                }
                out.extend_from_slice(&buffer[..read]);
            }
            Err(_) => return None,
        }
    }
}

fn gunzip(data: &[u8]) -> Option<Vec<u8>> {
    read_bounded(MultiGzDecoder::new(data))
}

fn unzlib(data: &[u8]) -> Option<Vec<u8>> {
    read_bounded(ZlibDecoder::new(data))
}

fn try_base64_decode(data: &[u8]) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(data).ok()?;
    let compact: String = text.chars().filter(|ch| !ch.is_whitespace()).collect();
    if compact.len() < 8 {
        return None;
    }
    let plausible = compact.bytes().all(|byte| {
        byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'=' | b'-' | b'_')
    });
    if !plausible {
        return None;
    }
    STANDARD
        .decode(compact.as_bytes())
        .or_else(|_| STANDARD_NO_PAD.decode(compact.as_bytes()))
        .or_else(|_| URL_SAFE.decode(compact.as_bytes()))
        .or_else(|_| URL_SAFE_NO_PAD.decode(compact.as_bytes()))
        .ok()
}

const SHARE_LINK_SCHEMES: [&str; 11] = [
    "ss://",
    "ssr://",
    "vmess://",
    "vless://",
    "trojan://",
    "hysteria://",
    "hysteria2://",
    "hy2://",
    "tuic://",
    "anytls://",
    "socks5://",
];

fn has_share_link_line(text: &str) -> bool {
    text.lines().any(|line| {
        let line = line.trim();
        SHARE_LINK_SCHEMES
            .iter()
            .any(|scheme| line.starts_with(scheme))
    })
}

/// Heuristic: does `bytes` look like a plain (uncompressed, unencoded) profile
/// or share-link list? Used to avoid mangling plain text through base64.
fn looks_like_config_text(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    let text = text.trim_start_matches('\u{feff}');
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    if has_share_link_line(trimmed) {
        return true;
    }
    const MARKERS: [&str; 10] = [
        "proxies:",
        "proxy-groups:",
        "rules:",
        "rule-providers:",
        "mixed-port:",
        "port:",
        "mode:",
        "dns:",
        "hosts:",
        "proxy-providers:",
    ];
    if MARKERS.iter().any(|marker| trimmed.contains(marker)) {
        return true;
    }
    // A YAML mapping whose first meaningful line ends with ':' is config-shaped.
    let first = trimmed
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('#'))
        .unwrap_or("");
    first.ends_with(':') && trimmed.contains('\n')
}

// ---------------------------------------------------------------------------
// Core RPC wrappers (profile validation / decryption / conversion)
// ---------------------------------------------------------------------------

/// A temporary file that deletes itself on drop unless disarmed.
struct TempFile {
    path: PathBuf,
    armed: bool,
}

impl TempFile {
    fn create(directory: &Path, tag: &str, bytes: &[u8]) -> Result<TempFile> {
        std::fs::create_dir_all(directory)?;
        let path = directory.join(format!(".{tag}-{}-{}.yaml", std::process::id(), next_seq()));
        std::fs::write(&path, bytes)?;
        Ok(TempFile { path, armed: true })
    }

    fn path(&self) -> &Path {
        &self.path
    }

    /// Keep the file (e.g. after it was renamed into place).
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Stage bytes where the core can read them: inside `paths.home_dir/temp` when
/// possible (required for an elevated core), else the system temp directory
/// (fine for an unprivileged core, which reads arbitrary paths).
fn stage_bytes(paths: &Paths, bytes: &[u8]) -> Result<TempFile> {
    let home_temp = paths.home_dir.join("temp");
    match TempFile::create(&home_temp, "flclash-profile", bytes) {
        Ok(staged) => Ok(staged),
        Err(first) => {
            TempFile::create(&std::env::temp_dir(), "flclash-profile", bytes).map_err(|_| first)
        }
    }
}

fn profile_ref(path: &Path) -> Value {
    json!({ "profile": { "path": path.to_string_lossy() } })
}

fn first_issue(result: &Value) -> Option<String> {
    let issues = result.get("issues").and_then(Value::as_array)?;
    let issue = issues.first()?;
    let message = issue
        .get("message")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| crate::error::message_of(issue));
    Some(message)
}

async fn validate_staged(api: &dyn CoreApi, staged: &Path) -> Result<Option<String>> {
    let result = api.rpc("config.validate", profile_ref(staged)).await?;
    Ok(first_issue(&result))
}

async fn validate_bytes(api: &dyn CoreApi, paths: &Paths, bytes: &[u8]) -> Result<Option<String>> {
    let staged = stage_bytes(paths, bytes)?;
    validate_staged(api, staged.path()).await
}

async fn decrypt_bytes(
    api: &dyn CoreApi,
    paths: &Paths,
    bytes: &[u8],
    secret: &str,
) -> Result<String> {
    let staged = stage_bytes(paths, bytes)?;
    let params = json!({
        "profile": { "path": staged.path().to_string_lossy() },
        "key": secret,
        "output": { "inline": true },
    });
    let result = api.rpc("config.decrypt", params).await?;
    result
        .get("text")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| CoreError::Core("config.decrypt returned no inline text".to_string()))
}

async fn convert_bytes(api: &dyn CoreApi, paths: &Paths, bytes: &[u8]) -> Result<Vec<Value>> {
    let staged = stage_bytes(paths, bytes)?;
    let result = api
        .rpc("convert.subscription", profile_ref(staged.path()))
        .await?;
    let proxies = result
        .get("proxies")
        .and_then(Value::as_array)
        .cloned()
        .ok_or_else(|| CoreError::Core("convert.subscription returned no proxies".to_string()))?;
    Ok(proxies)
}

/// Encode a converted proxy list as a `{proxies: [...]}` YAML document.
fn yaml_from_proxies(proxies: &[Value]) -> Result<String> {
    let document = json!({ "proxies": proxies });
    let text = serde_yaml::to_string(&document)?;
    Ok(text)
}

fn is_age_encrypted(bytes: &[u8]) -> bool {
    bytes.starts_with(AGE_ARMOR_HEADER)
}

/// Reject YAML documents that do not deserialize to a mapping.
///
/// The Concord core's `config.validate` accepts a few non-mapping documents
/// (for example a comment-only document, which parses as null), so a profile
/// must additionally be checked to be a YAML mapping before it is written or
/// replaced.  Documents that fail to parse at all (for example broken YAML or
/// share-link text) are left to the core's validator and the
/// `convert.subscription` path, so this returns `None` for them and never
/// blocks subscription conversion.
///
/// The message is the bare reason: `CoreError::InvalidConfig` renders as
/// `invalid config: {0}`, so callers see a single `invalid config:` prefix.
fn non_mapping_issue(bytes: &[u8]) -> Option<String> {
    match serde_yaml::from_slice::<Yaml>(bytes) {
        Ok(value) if !value.is_mapping() => {
            Some("profile must be a YAML mapping".to_string())
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Profile validation / preparation
// ---------------------------------------------------------------------------

/// Validate a profile file through the core RPCs.
///
/// Mirrors FlClash's `Controller.validateProfile`:
///
/// 1. An age-armored file is decrypted with `config.decrypt` and rewritten in
///    place as plaintext (an error is returned when no `age_secret` is given).
/// 2. `config.validate` is called; no issue means the file is valid.
/// 3. When validation reports an issue, the file may be a share-link list:
///    `convert.subscription` is tried, and if it yields proxies the file is
///    rewritten as `{proxies: [...]}` YAML and validated again.
///
/// Returns `None` when valid (possibly after rewriting `file`), otherwise the
/// first issue message reported by the core.
pub async fn prepare_profile_file(
    api: &dyn CoreApi,
    paths: &Paths,
    file: &Path,
    age_secret: Option<&str>,
) -> Result<Option<String>> {
    let mut bytes = std::fs::read(file)?;

    if is_age_encrypted(&bytes) {
        let secret = age_secret
            .map(str::trim)
            .filter(|secret| !secret.is_empty());
        let Some(secret) = secret else {
            return Err(CoreError::InvalidConfig(
                "profile is age-encrypted and requires a secret key".to_string(),
            ));
        };
        let plain = decrypt_bytes(api, paths, &bytes, secret).await?;
        bytes = plain.into_bytes();
        atomic_write(file, &bytes)?;
    }

    let Some(issue) = validate_bytes(api, paths, &bytes).await? else {
        // The core's validator accepts a few non-mapping documents (for
        // example a comment-only document, which parses as null); a profile
        // must still deserialize to a YAML mapping before we write or replace
        // it.  Broken YAML is left to the core validator / subscription
        // conversion path below.
        if let Some(issue) = non_mapping_issue(&bytes) {
            return Ok(Some(issue));
        }
        return Ok(None);
    };

    // The content failed validation: it may be a share-link list. `convert`
    // errors for ordinary broken YAML, in which case the validation issue is
    // the useful answer (FlClash does the same).
    let proxies = match convert_bytes(api, paths, &bytes).await {
        Ok(proxies) => proxies,
        Err(CoreError::Rpc { .. } | CoreError::InvalidConfig(_) | CoreError::Core(_)) => {
            return Ok(Some(issue));
        }
        Err(other) => return Err(other),
    };
    if proxies.is_empty() {
        return Ok(Some(issue));
    }
    let converted = yaml_from_proxies(&proxies)?;
    bytes = converted.into_bytes();
    atomic_write(file, &bytes)?;

    validate_bytes(api, paths, &bytes).await
}

/// Validate YAML content without touching any profile file. Returns the first
/// issue message, or `None` when the content is valid. Share-link content is
/// accepted (it is validated after conversion); age-encrypted content is
/// rejected because no secret key is available.
pub async fn validate_yaml_content(
    api: &dyn CoreApi,
    paths: &Paths,
    content: &str,
) -> Result<Option<String>> {
    let temp = TempFile::create(&paths.profiles_dir, "validate", content.as_bytes())?;
    prepare_profile_file(api, paths, temp.path(), None).await
}

// ---------------------------------------------------------------------------
// Profile creation / refresh / save
// ---------------------------------------------------------------------------

/// Serialises profile id allocation + file placement + DB upsert between
/// concurrent add operations.
static PROFILE_ID_LOCK: Mutex<()> = Mutex::new(());

fn lock_profile_ids() -> Result<MutexGuard<'static, ()>> {
    PROFILE_ID_LOCK
        .lock()
        .map_err(|_| CoreError::Other("profile id lock poisoned".to_string()))
}

fn default_label_from_url(url: &str) -> String {
    url::Url::parse(url.trim())
        .ok()
        .and_then(|parsed| parsed.host_str().map(str::to_string))
        .filter(|host| !host.is_empty())
        .unwrap_or_else(|| "Subscription".to_string())
}

fn resolve_add_label(explicit: &str, fetched: &FetchedSubscription, url: &str) -> String {
    let explicit = explicit.trim();
    if !explicit.is_empty() {
        return explicit.to_string();
    }
    if let Some(name) = fetched
        .filename
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        return name.to_string();
    }
    default_label_from_url(url)
}

/// Move a validated temp file into `profiles/<id>.yaml`.
fn place_profile_file(paths: &Paths, id: i64, temp: &mut TempFile) -> Result<PathBuf> {
    let dest = paths.profile_file(id);
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::rename(temp.path(), &dest)?;
    temp.disarm();
    Ok(dest)
}

/// Add a URL subscription profile.
///
/// Fetches the URL, decompresses an unlabeled body, validates it through
/// [`prepare_profile_file`] and, only when valid, stores it as
/// `profiles/<id>.yaml` together with a new [`Profile`] (kind `Url`,
/// `auto_update = true`). An invalid subscription returns
/// `CoreError::InvalidConfig(first_issue)` and leaves no profile behind.
pub async fn add_url_profile(
    api: &dyn CoreApi,
    paths: &Paths,
    store: &Store,
    label: &str,
    url: &str,
    user_agents: &[String],
) -> Result<Profile> {
    let fetched = fetch_subscription(url, user_agents).await?;
    let bytes = decompress_unlabeled(&fetched.bytes);
    let resolved_label = resolve_add_label(label, &fetched, url);

    let mut temp = TempFile::create(&paths.profiles_dir, "add-url", &bytes)?;
    if let Some(issue) = prepare_profile_file(api, paths, temp.path(), None).await? {
        return Err(ProfileIssue(issue).into());
    }

    let _guard = lock_profile_ids()?;
    let id = store.next_profile_id()?;
    let dest = place_profile_file(paths, id, &mut temp)?;

    let mut profile = Profile::new_url(resolved_label, url.trim());
    profile.id = id;
    profile.subscription_info = fetched.info.clone();
    profile.last_update = now_secs();
    if let Err(err) = store.upsert_profile(&profile) {
        let _ = std::fs::remove_file(&dest);
        return Err(err);
    }
    Ok(profile)
}

/// Re-fetch a URL subscription profile and replace its YAML file.
///
/// Keeps the profile's `label` (unless empty, then it is filled from the
/// response/host), `order`, `selected_map`, `unfold_set`, `auto_update`,
/// `age_secret_key` and other metadata; updates `subscription_info` and
/// `last_update`. When the new content is missing or invalid the old file and
/// metadata are left untouched.
pub async fn refresh_url_profile(
    api: &dyn CoreApi,
    paths: &Paths,
    store: &Store,
    id: i64,
    user_agents: &[String],
) -> Result<Profile> {
    let existing = store
        .get_profile(id)?
        .ok_or_else(|| CoreError::NotFound(format!("profile {id}")))?;
    if existing.kind != ProfileType::Url || existing.url.trim().is_empty() {
        return Err(CoreError::InvalidConfig(format!(
            "profile {id} is not a subscription profile"
        )));
    }

    let fetched = fetch_subscription(&existing.url, user_agents).await?;
    let bytes = decompress_unlabeled(&fetched.bytes);
    let mut temp = TempFile::create(&paths.profiles_dir, "refresh", &bytes)?;
    if let Some(issue) =
        prepare_profile_file(api, paths, temp.path(), existing.age_secret_key.as_deref()).await?
    {
        return Err(ProfileIssue(issue).into());
    }

    let dest = paths.profile_file(id);
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::rename(temp.path(), &dest)?;
    temp.disarm();

    let fallback_label = fetched
        .filename
        .clone()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| default_label_from_url(&existing.url));
    let updated = store.update_profile(id, |profile| {
        if profile.label.trim().is_empty() {
            profile.label = fallback_label;
        }
        profile.subscription_info = fetched.info.clone();
        profile.last_update = now_secs();
    })?;
    match updated {
        Some(profile) => Ok(profile),
        None => {
            // The profile was deleted while the refresh was in flight.
            let _ = std::fs::remove_file(&dest);
            Err(CoreError::NotFound(format!("profile {id}")))
        }
    }
}

/// Add a local (file) profile from raw YAML/plain bytes.
///
/// The content is validated (share-link content is converted, age-encrypted
/// content is rejected because no secret key is available), then stored as
/// `profiles/<id>.yaml` with a new `File` profile.
pub async fn add_file_profile(
    api: &dyn CoreApi,
    paths: &Paths,
    store: &Store,
    label: &str,
    bytes: Vec<u8>,
) -> Result<Profile> {
    let mut temp = TempFile::create(&paths.profiles_dir, "add-file", &bytes)?;
    if let Some(issue) = prepare_profile_file(api, paths, temp.path(), None).await? {
        return Err(ProfileIssue(issue).into());
    }
    let resolved = if label.trim().is_empty() {
        "Local profile".to_string()
    } else {
        label.trim().to_string()
    };

    let _guard = lock_profile_ids()?;
    let id = store.next_profile_id()?;
    let dest = place_profile_file(paths, id, &mut temp)?;

    let mut profile = Profile::default();
    profile.id = id;
    profile.label = resolved;
    profile.kind = ProfileType::File;
    profile.last_update = now_secs();
    if let Err(err) = store.upsert_profile(&profile) {
        let _ = std::fs::remove_file(&dest);
        return Err(err);
    }
    Ok(profile)
}

/// Add a custom profile from YAML content.
///
/// The content is validated (share-link lists are converted to proxies YAML)
/// before anything is written; the validated content is stored as
/// `profiles/<id>.yaml` with a new `Custom` profile.
pub async fn add_custom_profile(
    api: &dyn CoreApi,
    paths: &Paths,
    store: &Store,
    label: &str,
    content: &str,
) -> Result<Profile> {
    let mut temp = TempFile::create(&paths.profiles_dir, "add-custom", content.as_bytes())?;
    if let Some(issue) = prepare_profile_file(api, paths, temp.path(), None).await? {
        return Err(ProfileIssue(issue).into());
    }
    let resolved = if label.trim().is_empty() {
        "Custom profile".to_string()
    } else {
        label.trim().to_string()
    };

    let _guard = lock_profile_ids()?;
    let id = store.next_profile_id()?;
    let dest = place_profile_file(paths, id, &mut temp)?;

    let mut profile = Profile::new_custom(resolved, content);
    profile.id = id;
    if let Err(err) = store.upsert_profile(&profile) {
        let _ = std::fs::remove_file(&dest);
        return Err(err);
    }
    Ok(profile)
}

/// Validate and save new content for an existing profile (of any kind).
///
/// The profile's metadata (kind, label, url, order, selections, ...) is kept;
/// only the YAML file and `last_update` change. An invalid document leaves the
/// existing file untouched.
pub async fn save_profile_content(
    api: &dyn CoreApi,
    paths: &Paths,
    store: &Store,
    id: i64,
    content: &str,
) -> Result<Profile> {
    let existing = store
        .get_profile(id)?
        .ok_or_else(|| CoreError::NotFound(format!("profile {id}")))?;
    let mut temp = TempFile::create(&paths.profiles_dir, "save", content.as_bytes())?;
    if let Some(issue) =
        prepare_profile_file(api, paths, temp.path(), existing.age_secret_key.as_deref()).await?
    {
        return Err(ProfileIssue(issue).into());
    }

    let dest = place_profile_file(paths, id, &mut temp)?;
    let updated = store.update_profile(id, |profile| {
        profile.last_update = now_secs();
    })?;
    match updated {
        Some(profile) => Ok(profile),
        None => {
            let _ = std::fs::remove_file(&dest);
            Err(CoreError::NotFound(format!("profile {id}")))
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use async_trait::async_trait;
    use flate2::write::{GzEncoder, ZlibEncoder};
    use flate2::Compression;

    fn yaml_map(text: &str) -> Mapping {
        let value: Yaml = serde_yaml::from_str(text).unwrap();
        value.as_mapping().unwrap().clone()
    }

    fn yaml_get<'a>(map: &'a Mapping, key: &str) -> &'a Yaml {
        map.get(key)
            .unwrap_or_else(|| panic!("missing key `{key}`"))
    }

    fn yaml_str(map: &Mapping, key: &str) -> String {
        yaml_get(map, key).as_str().unwrap().to_string()
    }

    const PROFILE: &str = r#"
mixed-port: 9999
port: 7891
socks-port: 7892
redir-port: 7893
tproxy-port: 7894
allow-lan: true
bind-address: 127.0.0.1
mode: global
log-level: debug
ipv6: true
find-process-mode: always
unified-delay: false
tcp-concurrent: false
external-controller: 0.0.0.0:9090
secret: hunter2
geo-auto-update: true
proxies:
  - name: n1
    type: ss
    server: 1.2.3.4
    port: 443
    cipher: aes-128-gcm
    password: pw
proxy-groups:
  - name: PROXY
    type: select
    proxies: [n1]
rules:
  - MATCH,PROXY
hosts:
  example.com: 1.1.1.1
"#;

    #[test]
    fn build_overrides_engine_keys_and_keeps_profile_sections() {
        let settings = AppSettings::default();
        let merged = ConfigBuilder::build(&settings, PROFILE).unwrap();
        let map = yaml_map(&merged);

        // Ports: mixed port from settings, all other inbounds off.
        assert_eq!(yaml_get(&map, "mixed-port").as_u64(), Some(7890));
        for key in ["port", "socks-port", "redir-port", "tproxy-port"] {
            assert_eq!(yaml_get(&map, key).as_u64(), Some(0), "{key}");
        }
        assert_eq!(yaml_get(&map, "allow-lan").as_bool(), Some(false));
        assert_eq!(yaml_str(&map, "bind-address"), "*");
        assert_eq!(yaml_str(&map, "mode"), "rule");
        assert_eq!(yaml_str(&map, "log-level"), "info");
        assert_eq!(yaml_get(&map, "ipv6").as_bool(), Some(false));
        assert_eq!(yaml_str(&map, "find-process-mode"), "strict");
        assert_eq!(yaml_get(&map, "unified-delay").as_bool(), Some(true));
        assert_eq!(yaml_get(&map, "tcp-concurrent").as_bool(), Some(true));
        assert_eq!(yaml_str(&map, "external-controller"), "");
        assert_eq!(yaml_str(&map, "secret"), "");
        assert_eq!(yaml_get(&map, "geo-auto-update").as_bool(), Some(false));

        // Profile-owned sections survive untouched.
        let proxies = yaml_get(&map, "proxies").as_sequence().unwrap();
        assert_eq!(proxies.len(), 1);
        assert_eq!(proxies[0].get("name").and_then(Yaml::as_str), Some("n1"));
        let groups = yaml_get(&map, "proxy-groups").as_sequence().unwrap();
        assert_eq!(groups[0].get("name").and_then(Yaml::as_str), Some("PROXY"));
        let rules = yaml_get(&map, "rules").as_sequence().unwrap();
        assert_eq!(rules[0].as_str(), Some("MATCH,PROXY"));
        let hosts = yaml_get(&map, "hosts").as_mapping().unwrap();
        assert_eq!(
            hosts.get("example.com").and_then(Yaml::as_str),
            Some("1.1.1.1")
        );

        // profile block is pinned off.
        let profile = yaml_get(&map, "profile").as_mapping().unwrap();
        assert_eq!(
            profile.get("store-selected").and_then(Yaml::as_bool),
            Some(false)
        );
        assert_eq!(
            profile.get("store-fake-ip").and_then(Yaml::as_bool),
            Some(false)
        );

        // TUN off by default, even though the profile did not define it.
        let tun = yaml_get(&map, "tun").as_mapping().unwrap();
        assert_eq!(tun.get("enable").and_then(Yaml::as_bool), Some(false));

        // No DNS override, and the profile had no dns section.
        assert!(map.get("dns").is_none());
    }

    #[test]
    fn build_applies_tun_settings() {
        let mut settings = AppSettings::default();
        settings.tun_enable = true;
        settings.tun_stack = TunStack::Gvisor;
        settings.tun_auto_route = true;
        settings.tun_auto_detect_interface = false;
        settings.tun_strict_route = true;
        settings.tun_dns_hijack = true;
        settings.tun_mtu = 1400;
        let merged = ConfigBuilder::build(&settings, "proxies: []\n").unwrap();
        let map = yaml_map(&merged);
        let tun = yaml_get(&map, "tun").as_mapping().unwrap();
        assert_eq!(tun.get("enable").and_then(Yaml::as_bool), Some(true));
        assert_eq!(tun.get("device").and_then(Yaml::as_str), Some(TUN_DEVICE));
        assert_eq!(tun.get("stack").and_then(Yaml::as_str), Some("gvisor"));
        assert_eq!(tun.get("auto-route").and_then(Yaml::as_bool), Some(true));
        assert_eq!(
            tun.get("auto-detect-interface").and_then(Yaml::as_bool),
            Some(false)
        );
        assert_eq!(tun.get("strict-route").and_then(Yaml::as_bool), Some(true));
        assert_eq!(tun.get("mtu").and_then(Yaml::as_u64), Some(1400));
        let hijack = tun.get("dns-hijack").and_then(Yaml::as_sequence).unwrap();
        assert_eq!(hijack.len(), 1);
        assert_eq!(hijack[0].as_str(), Some("any:53"));
        // auto-route excludes private ranges unless the profile already listed
        // its own exclusions.
        let excluded = tun
            .get("route-exclude-address")
            .and_then(Yaml::as_sequence)
            .unwrap();
        assert_eq!(excluded.len(), PRIVATE_ROUTE_ADDRESS.len());
    }

    #[test]
    fn build_without_dns_hijack_emits_empty_list() {
        let mut settings = AppSettings::default();
        settings.tun_enable = true;
        settings.tun_dns_hijack = false;
        settings.tun_auto_route = false;
        let merged = ConfigBuilder::build(&settings, "proxies: []\n").unwrap();
        let map = yaml_map(&merged);
        let tun = yaml_get(&map, "tun").as_mapping().unwrap();
        let hijack = tun.get("dns-hijack").and_then(Yaml::as_sequence).unwrap();
        assert!(hijack.is_empty());
        // auto-route disabled → no route exclusions added.
        assert!(tun.get("route-exclude-address").is_none());
    }

    #[test]
    fn build_keeps_profile_tun_route_exclusions() {
        let profile = r#"
tun:
  enable: true
  route-exclude-address: [10.0.0.0/8]
proxies: []
"#;
        let mut settings = AppSettings::default();
        settings.tun_enable = true;
        let merged = ConfigBuilder::build(&settings, profile).unwrap();
        let map = yaml_map(&merged);
        let tun = yaml_get(&map, "tun").as_mapping().unwrap();
        let excluded = tun
            .get("route-exclude-address")
            .and_then(Yaml::as_sequence)
            .unwrap();
        assert_eq!(excluded.len(), 1);
        assert_eq!(excluded[0].as_str(), Some("10.0.0.0/8"));
    }

    #[test]
    fn build_disables_tun_from_profile_when_setting_is_off() {
        let profile = "tun:\n  enable: true\n  device: evil\nproxies: []\n";
        let settings = AppSettings::default();
        let merged = ConfigBuilder::build(&settings, profile).unwrap();
        let map = yaml_map(&merged);
        let tun = yaml_get(&map, "tun").as_mapping().unwrap();
        assert_eq!(tun.get("enable").and_then(Yaml::as_bool), Some(false));
        assert!(tun.get("device").is_none());
    }

    #[test]
    fn build_keeps_profile_dns_unless_override_is_on() {
        let profile = "dns:\n  enable: true\n  listen: 127.0.0.1:1053\n  nameserver: [1.1.1.1]\nproxies: []\n";
        let settings = AppSettings::default();
        let merged = ConfigBuilder::build(&settings, profile).unwrap();
        let map = yaml_map(&merged);
        let dns = yaml_get(&map, "dns").as_mapping().unwrap();
        assert_eq!(
            dns.get("nameserver").and_then(Yaml::as_sequence).unwrap()[0].as_str(),
            Some("1.1.1.1")
        );

        let mut override_settings = AppSettings::default();
        override_settings.dns_override = true;
        override_settings.ipv6 = true;
        let merged = ConfigBuilder::build(&override_settings, profile).unwrap();
        let map = yaml_map(&merged);
        let dns = yaml_get(&map, "dns").as_mapping().unwrap();
        assert_eq!(dns.get("enable").and_then(Yaml::as_bool), Some(true));
        assert_eq!(dns.get("listen").and_then(Yaml::as_str), Some(DNS_LISTEN));
        assert_eq!(
            dns.get("enhanced-mode").and_then(Yaml::as_str),
            Some("fake-ip")
        );
        assert_eq!(
            dns.get("fake-ip-range").and_then(Yaml::as_str),
            Some(FAKE_IP_RANGE)
        );
        assert_eq!(dns.get("ipv6").and_then(Yaml::as_bool), Some(true));
        let nameservers = dns.get("nameserver").and_then(Yaml::as_sequence).unwrap();
        assert!(nameservers
            .iter()
            .any(|v| v.as_str() == Some("https://doh.pub/dns-query")));
        assert_eq!(nameservers.len(), 2);
    }

    #[test]
    fn build_overrides_unknown_profile_keys_and_keeps_order() {
        let profile = "proxies: []\nunknown-key: keep-me\nmode: direct\n";
        let settings = AppSettings::default();
        let merged = ConfigBuilder::build(&settings, profile).unwrap();
        let map = yaml_map(&merged);
        assert!(map.contains_key("unknown-key"));
        assert_eq!(yaml_str(&map, "mode"), "rule");
    }

    #[test]
    fn build_drops_dead_dns_upstreams_from_the_profile_dns() {
        let profile = "dns:\n  enable: true\n  nameserver: ['https://doh.pub/dns-query', 'https://doh.dns.sb/dns-query']\n  fallback: ['https://dns.cloudflare.com/dns-query', 'https://dns.google/dns-query', 'https://doh.dns.sb/dns-query', 'tls://8.8.4.4:853']\n  default-nameserver: [119.29.29.29, 'dns.sb']\nproxies: []\n";
        let settings = AppSettings::default();
        let merged = ConfigBuilder::build(&settings, profile).unwrap();
        let map = yaml_map(&merged);
        let dns = yaml_get(&map, "dns").as_mapping().unwrap();
        let fallback: Vec<&str> = dns
            .get("fallback")
            .and_then(Yaml::as_sequence)
            .unwrap()
            .iter()
            .filter_map(Yaml::as_str)
            .collect();
        assert_eq!(
            fallback,
            vec![
                "https://dns.cloudflare.com/dns-query",
                "https://dns.google/dns-query",
                "tls://8.8.4.4:853"
            ]
        );
        let nameserver: Vec<&str> = dns
            .get("nameserver")
            .and_then(Yaml::as_sequence)
            .unwrap()
            .iter()
            .filter_map(Yaml::as_str)
            .collect();
        assert_eq!(nameserver, vec!["https://doh.pub/dns-query"]);
        let defaults: Vec<&str> = dns
            .get("default-nameserver")
            .and_then(Yaml::as_sequence)
            .unwrap()
            .iter()
            .filter_map(Yaml::as_str)
            .collect();
        assert_eq!(defaults, vec!["119.29.29.29"]);

        let ignored = ignored_dns_upstreams(profile);
        assert_eq!(
            ignored,
            vec![
                "https://doh.dns.sb/dns-query".to_string(),
                "dns.sb".to_string()
            ]
        );
    }

    #[test]
    fn build_keeps_live_dns_upstreams() {
        let profile = "dns:\n  fallback: ['https://doh.sbs/dns-query', 'https://dns.google/dns-query', 'tls://8.8.4.4:853', '1.1.1.1']\nproxies: []\n";
        let settings = AppSettings::default();
        let merged = ConfigBuilder::build(&settings, profile).unwrap();
        let map = yaml_map(&merged);
        let dns = yaml_get(&map, "dns").as_mapping().unwrap();
        let fallback: Vec<&str> = dns
            .get("fallback")
            .and_then(Yaml::as_sequence)
            .unwrap()
            .iter()
            .filter_map(Yaml::as_str)
            .collect();
        assert_eq!(fallback.len(), 4);
        assert!(ignored_dns_upstreams(profile).is_empty());
    }

    #[test]
    fn dns_override_replaces_the_profile_dns_without_dead_upstreams() {
        let profile =
            "dns:\n  fallback: ['https://doh.dns.sb/dns-query']\nproxies: []\n";
        let mut settings = AppSettings::default();
        settings.dns_override = true;
        let merged = ConfigBuilder::build(&settings, profile).unwrap();
        let map = yaml_map(&merged);
        let dns = yaml_get(&map, "dns").as_mapping().unwrap();
        let text = serde_yaml::to_string(dns).unwrap();
        assert!(!text.contains("dns.sb"), "{text}");
        let fallback = dns.get("fallback").and_then(Yaml::as_sequence);
        assert!(
            fallback.map(|items| items.is_empty()).unwrap_or(true),
            "{text}"
        );
    }

    #[test]
    fn classifies_dns_upstream_hosts() {
        for dead in [
            "https://doh.dns.sb/dns-query",
            "tls://doh.dns.sb:853",
            "dns.sb",
            "https://dns.sb/dns-query",
            "https://doh.sb/dns-query",
            "https://doh.dns.sb./dns-query",
        ] {
            assert!(is_dead_dns_upstream(dead), "{dead}");
        }
        for live in [
            "https://doh.pub/dns-query",
            "https://dns.google/dns-query",
            "https://doh.sbs/dns-query",
            "https://dns.google/dns-query?x=dns.sb",
            "tls://8.8.4.4:853",
            "1.1.1.1",
            "[::1]:53",
            "127.0.0.1:5353",
            "dhcp://en0",
        ] {
            assert!(!is_dead_dns_upstream(live), "{live}");
        }
    }

    #[test]
    fn build_rejects_invalid_yaml() {
        let settings = AppSettings::default();
        let err = ConfigBuilder::build(&settings, "proxies: [unclosed").unwrap_err();
        assert!(matches!(err, CoreError::Yaml(_)), "unexpected: {err}");
    }

    #[test]
    fn build_rejects_non_mapping_documents() {
        let settings = AppSettings::default();
        for bad in ["", "- a\n- b\n", "just a string\n"] {
            let err = ConfigBuilder::build(&settings, bad).unwrap_err();
            assert!(
                matches!(err, CoreError::InvalidConfig(ref message) if message.contains("mapping")),
                "unexpected for {bad:?}: {err}"
            );
        }
    }

    #[test]
    fn build_config_alias_matches_config_builder() {
        let settings = AppSettings::default();
        assert_eq!(
            build_config(&settings, "proxies: []\n").unwrap(),
            ConfigBuilder::build(&settings, "proxies: []\n").unwrap()
        );
    }

    // ---- subscription header parsing -------------------------------------

    #[test]
    fn parses_subscription_userinfo_header() {
        let info = subscription_info_from_header(
            "upload=100; download=200; total=1000; expire=1800000000",
        )
        .unwrap();
        assert_eq!(info.upload, 100);
        assert_eq!(info.download, 200);
        assert_eq!(info.total, 1000);
        assert_eq!(info.expire, 1_800_000_000);

        // Case-insensitive keys, odd spacing, integer-looking floats.
        let info =
            subscription_info_from_header("Upload=1.5e3; DOWNLOAD = 42; Total=1024; expire=0")
                .unwrap();
        assert_eq!(info.upload, 1500);
        assert_eq!(info.download, 42);
        assert_eq!(info.total, 1024);
        assert_eq!(info.expire, 0);

        // Unknown fields are ignored; partial headers still work.
        let info = subscription_info_from_header("upload=7; foo=bar; total=9").unwrap();
        assert_eq!(info.upload, 7);
        assert_eq!(info.download, 0);
        assert_eq!(info.total, 9);

        assert!(subscription_info_from_header("").is_none());
        assert!(subscription_info_from_header("foo=bar; baz").is_none());
        assert!(subscription_info_from_header("upload=not-a-number").is_none());
    }

    #[test]
    fn parses_filename_from_content_disposition() {
        assert_eq!(
            filename_from_content_disposition("attachment; filename=\"sub.yaml\"").as_deref(),
            Some("sub.yaml")
        );
        assert_eq!(
            filename_from_content_disposition("attachment;filename=noquotes.yml").as_deref(),
            Some("noquotes.yml")
        );
        // RFC 5987 extended parameter wins over the ASCII fallback.
        assert_eq!(
            filename_from_content_disposition(
                "attachment; filename=\"fallback.yaml\"; filename*=UTF-8''%E6%B5%8B%E8%AF%95.yaml"
            )
            .as_deref(),
            Some("测试.yaml")
        );
        // An invalid extended parameter falls back to `filename`.
        assert_eq!(
            filename_from_content_disposition(
                "inline; filename*=UTF-8''%FF%FE.yaml; filename=\"plain.yaml\""
            )
            .as_deref(),
            Some("plain.yaml")
        );
        // Quoted values may contain `;` and escaped quotes.
        assert_eq!(
            filename_from_content_disposition("attachment; filename=\"a;b\\\"c.yaml\"").as_deref(),
            Some("a;b\"c.yaml")
        );
        // Path components are stripped and dot names rejected.
        assert_eq!(
            filename_from_content_disposition("attachment; filename=\"../../etc/passwd\"")
                .as_deref(),
            Some("passwd")
        );
        assert_eq!(
            filename_from_content_disposition("attachment; filename=\"..\""),
            None
        );
        assert_eq!(filename_from_content_disposition("attachment"), None);
        assert_eq!(filename_from_content_disposition(""), None);
        // Header names are case-insensitive and parameters may repeat; last
        // `filename*` wins, first plain `filename` wins.
        assert_eq!(
            filename_from_content_disposition(
                "attachment; NAME=\"ignored\"; FILENAME=\"First.yaml\"; filename=Second.yaml"
            )
            .as_deref(),
            Some("First.yaml")
        );
    }

    // ---- decompress_unlabeled --------------------------------------------

    fn gzip(data: &[u8]) -> Vec<u8> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    fn zlib(data: &[u8]) -> Vec<u8> {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    const YAML_SUB: &[u8] = b"proxies:\n  - name: n1\n    type: ss\n    server: 1.2.3.4\n    port: 443\n    cipher: aes-128-gcm\n    password: pw\n";

    #[test]
    fn decompress_passes_plain_yaml_through() {
        assert_eq!(decompress_unlabeled(YAML_SUB), YAML_SUB);
        // Plain share links too.
        let links = b"ss://YWVzLTEyOC1nY206cHc@1.2.3.4:443#n1\n";
        assert_eq!(decompress_unlabeled(links), links);
    }

    #[test]
    fn decompress_handles_gzip_and_zlib() {
        assert_eq!(decompress_unlabeled(&gzip(YAML_SUB)), YAML_SUB);
        assert_eq!(decompress_unlabeled(&zlib(YAML_SUB)), YAML_SUB);
        // Corrupt gzip magic returns the input unchanged.
        let corrupt = [0x1f, 0x8b, 0x00, 0x01, 0x02];
        assert_eq!(decompress_unlabeled(&corrupt), corrupt);
    }

    #[test]
    fn decompress_handles_base64_wrapped_payloads() {
        let b64_plain = STANDARD.encode(YAML_SUB);
        assert_eq!(decompress_unlabeled(b64_plain.as_bytes()), YAML_SUB);

        let b64_gzip = STANDARD.encode(gzip(YAML_SUB));
        assert_eq!(decompress_unlabeled(b64_gzip.as_bytes()), YAML_SUB);

        // URL-safe alphabet, no padding, whitespace/newlines inside.
        let b64_url = URL_SAFE_NO_PAD.encode(gzip(YAML_SUB));
        let wrapped = format!("  {}\n{}\n", &b64_url[..16], &b64_url[16..]);
        assert_eq!(decompress_unlabeled(wrapped.as_bytes()), YAML_SUB);

        // Base64 over share links.
        let links = b"trojan://pw@example.com:443#node\n";
        let b64_links = STANDARD_NO_PAD.encode(links);
        assert_eq!(decompress_unlabeled(b64_links.as_bytes()), links);
    }

    #[test]
    fn decompress_leaves_unrecognised_input_unchanged() {
        assert_eq!(
            decompress_unlabeled(b"hello world, not a profile"),
            b"hello world, not a profile"
        );
        assert_eq!(decompress_unlabeled(b""), b"");
        assert_eq!(
            decompress_unlabeled(&[0x00, 0x01, 0x02, 0x03]),
            &[0x00, 0x01, 0x02, 0x03]
        );
    }

    // ---- non-mapping YAML rejection (Round 2 QA fix) ----------------------

    const NOT_A_MAPPING: &str = "profile must be a YAML mapping";

    struct FlowFixture {
        _tmp: tempfile::TempDir,
        paths: Paths,
        store: Store,
    }

    fn flow_fixture() -> FlowFixture {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let paths = Paths::discover().with_data_dir(&data_dir);
        std::fs::create_dir_all(&paths.profiles_dir).unwrap();
        std::fs::create_dir_all(&paths.home_dir).unwrap();
        let store = Store::open(&paths.database_path).unwrap();
        FlowFixture {
            _tmp: tmp,
            paths,
            store,
        }
    }

    /// `config.validate` always reports no issues (this is what the real core
    /// does for a comment-only document); any other RPC is a test failure.
    struct LenientValidateApi;

    #[async_trait]
    impl CoreApi for LenientValidateApi {
        async fn rpc(&self, method: &str, _params: Value) -> Result<Value, CoreError> {
            match method {
                "config.validate" => Ok(json!({"issues": []})),
                other => Err(CoreError::Core(format!("unexpected RPC `{other}`"))),
            }
        }
    }

    /// Share-link flow: the first validate reports an issue,
    /// `convert.subscription` yields one proxy and the second validate passes.
    struct ShareLinkApi {
        validate_calls: AtomicUsize,
        convert_calls: AtomicUsize,
    }

    impl ShareLinkApi {
        fn new() -> Self {
            Self {
                validate_calls: AtomicUsize::new(0),
                convert_calls: AtomicUsize::new(0),
            }
        }
    }

    #[async_trait]
    impl CoreApi for ShareLinkApi {
        async fn rpc(&self, method: &str, _params: Value) -> Result<Value, CoreError> {
            match method {
                "config.validate" => {
                    let call = self.validate_calls.fetch_add(1, Ordering::SeqCst);
                    if call == 0 {
                        Ok(
                            json!({"issues": [{"message": "yaml: unmarshal errors", "type": "yaml"}]}),
                        )
                    } else {
                        Ok(json!({"issues": []}))
                    }
                }
                "convert.subscription" => {
                    self.convert_calls.fetch_add(1, Ordering::SeqCst);
                    Ok(json!({
                        "proxies": [{
                            "name": "hk",
                            "type": "ss",
                            "server": "1.2.3.4",
                            "port": "443",
                            "cipher": "aes-128-gcm",
                            "password": "pw"
                        }]
                    }))
                }
                other => Err(CoreError::Core(format!("unexpected RPC `{other}`"))),
            }
        }
    }

    #[test]
    fn non_mapping_issue_flags_every_non_mapping_document() {
        // Comment-only / empty documents deserialize as null.
        for content in ["# foo\n", "# qa\n", "", "\n\n", "---\n", "null\n", "~\n"] {
            assert_eq!(
                non_mapping_issue(content.as_bytes()).as_deref(),
                Some(NOT_A_MAPPING),
                "content {content:?}"
            );
        }
        // Sequences and scalars are not mappings either.
        for content in [
            "- a\n",
            "- a\n- b\n",
            "hello\n",
            "42\n",
            "\"quoted\"\n",
            "true\n",
        ] {
            assert_eq!(
                non_mapping_issue(content.as_bytes()).as_deref(),
                Some(NOT_A_MAPPING),
                "content {content:?}"
            );
        }
    }

    #[test]
    fn non_mapping_issue_allows_mappings_and_unparsable_input() {
        for content in [
            "proxies: []\n",
            "mixed-port: 7890\n",
            "{}\n",
            "proxies:\n  - name: p1\n",
        ] {
            assert_eq!(
                non_mapping_issue(content.as_bytes()),
                None,
                "content {content:?}"
            );
        }
        // Broken YAML is left to the core validator / subscription conversion.
        for content in ["a: [\n", "proxies: [unclosed\n", "foo: 'unterminated\n"] {
            assert_eq!(
                non_mapping_issue(content.as_bytes()),
                None,
                "content {content:?}"
            );
        }
    }

    #[tokio::test]
    async fn prepare_rejects_non_mapping_documents_and_leaves_the_file_alone() {
        let f = flow_fixture();
        let api = LenientValidateApi;
        for (index, content) in ["# qa\n", "", "\n\n", "- a\n", "hello\n"]
            .into_iter()
            .enumerate()
        {
            let path = f
                .paths
                .profiles_dir
                .join(format!("non-mapping-{index}.yaml"));
            std::fs::write(&path, content).unwrap();
            let issue = prepare_profile_file(&api, &f.paths, &path, None)
                .await
                .unwrap();
            assert_eq!(issue.as_deref(), Some(NOT_A_MAPPING), "content {content:?}");
            // `prepare_profile_file` only rewrites age-encrypted or converted
            // content; a rejected plain document is left as written.
            assert_eq!(std::fs::read_to_string(&path).unwrap(), content);
        }

        // A mapping still validates cleanly.
        let valid_path = f.paths.profiles_dir.join("mapping.yaml");
        std::fs::write(&valid_path, "proxies: []\n").unwrap();
        let issue = prepare_profile_file(&api, &f.paths, &valid_path, None)
            .await
            .unwrap();
        assert_eq!(issue, None);
        assert_eq!(
            std::fs::read_to_string(&valid_path).unwrap(),
            "proxies: []\n"
        );
    }

    #[tokio::test]
    async fn add_custom_profile_rejects_non_mapping_content_without_creating_a_profile() {
        let f = flow_fixture();
        let api = LenientValidateApi;
        for content in ["# qa\n", "", "- a\n", "hello\n"] {
            let err = add_custom_profile(&api, &f.paths, &f.store, "QA", content)
                .await
                .unwrap_err();
            match err {
                CoreError::InvalidConfig(message) => {
                    assert_eq!(message, NOT_A_MAPPING, "content {content:?}");
                }
                other => panic!("expected InvalidConfig for {content:?}, got {other:?}"),
            }
            // Nothing was persisted and the staging file was cleaned up.
            assert!(f.store.list_profiles().unwrap().is_empty());
            assert_eq!(std::fs::read_dir(&f.paths.profiles_dir).unwrap().count(), 0);
        }
    }

    #[tokio::test]
    async fn save_profile_content_rejects_non_mapping_and_keeps_the_existing_file() {
        let f = flow_fixture();
        let api = LenientValidateApi;
        let created = add_custom_profile(&api, &f.paths, &f.store, "QA", "proxies: []\n")
            .await
            .unwrap();
        let file = f.paths.profile_file(created.id);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "proxies: []\n");
        let last_update_before = created.last_update;

        for content in ["# qa\n", "", "\n\n", "- a\n", "hello\n"] {
            let err = save_profile_content(&api, &f.paths, &f.store, created.id, content)
                .await
                .unwrap_err();
            match err {
                CoreError::InvalidConfig(message) => {
                    assert_eq!(message, NOT_A_MAPPING, "content {content:?}");
                }
                other => panic!("expected InvalidConfig for {content:?}, got {other:?}"),
            }
            // The existing profile file and metadata are untouched.
            assert_eq!(
                std::fs::read_to_string(&file).unwrap(),
                "proxies: []\n",
                "content {content:?}"
            );
            let current = f.store.get_profile(created.id).unwrap().unwrap();
            assert_eq!(current.last_update, last_update_before);
            assert_eq!(current.label, "QA");
            assert_eq!(current.kind, ProfileType::Custom);
        }

        // A real mapping still saves and replaces the file content.
        let saved = save_profile_content(
            &api,
            &f.paths,
            &f.store,
            created.id,
            "proxies: []\nmixed-port: 7890\n",
        )
        .await
        .unwrap();
        assert_eq!(saved.id, created.id);
        assert_eq!(saved.kind, ProfileType::Custom);
        assert_eq!(saved.label, "QA");
        assert!(saved.last_update >= last_update_before);
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "proxies: []\nmixed-port: 7890\n"
        );
    }

    #[tokio::test]
    async fn share_link_content_still_reaches_convert_subscription() {
        // The non-mapping check must not pre-empt the conversion branch: the
        // core validator reports an issue first, then convert.subscription runs
        // and the rewritten `{proxies: [...]}` document validates cleanly.
        let f = flow_fixture();
        let api = ShareLinkApi::new();
        let path = f.paths.profiles_dir.join("links.yaml");
        let links =
            "ss://YWVzLTEyOC1nY206cHc@1.2.3.4:443#hk\nss://YWVzLTEyOC1nY206cHc@5.6.7.8:443#us\n";
        std::fs::write(&path, links).unwrap();

        let issue = prepare_profile_file(&api, &f.paths, &path, None)
            .await
            .unwrap();
        assert_eq!(issue, None);
        assert_eq!(api.convert_calls.load(Ordering::SeqCst), 1);
        assert_eq!(api.validate_calls.load(Ordering::SeqCst), 2);

        let rewritten = std::fs::read_to_string(&path).unwrap();
        let document: Yaml = serde_yaml::from_str(&rewritten).unwrap();
        let proxies = document
            .as_mapping()
            .and_then(|mapping| mapping.get("proxies"))
            .and_then(Yaml::as_sequence)
            .expect("converted document must be a mapping with proxies");
        assert_eq!(proxies.len(), 1);
        assert_eq!(
            proxies[0].get("name").and_then(Yaml::as_str),
            Some("hk"),
            "rewritten YAML: {rewritten}"
        );
    }

    const PREVIEW_PROFILE: &str = r#"
proxies:
  - {name: first, type: ss, server: 1.1.1.1, port: 443, cipher: aes-128-gcm, password: pw}
  - {name: second, type: ss, server: 1.1.1.2, port: 443, cipher: aes-128-gcm, password: pw}
proxy-groups:
  - {name: SELECT, type: select, proxies: [first, second]}
  - {name: AUTO, type: url-test, proxies: [first, second], url: "https://cp.cloudflare.com/generate_204", interval: 600}
  - {name: HIDDEN, type: select, proxies: [first], hidden: true}
rules:
  - MATCH,SELECT
"#;

    #[test]
    fn preview_proxy_groups_mirrors_the_profile_and_selections() {
        let mut selected = BTreeMap::new();
        selected.insert("SELECT".to_string(), "second".to_string());
        let preview = preview_proxy_groups(PREVIEW_PROFILE, &selected).unwrap();

        assert_eq!(preview.order, vec!["SELECT", "AUTO", "HIDDEN"]);
        let nodes: Vec<_> = preview
            .nodes
            .iter()
            .map(|n| (n.name.as_str(), n.kind.as_str()))
            .collect();
        assert_eq!(nodes, vec![("first", "ss"), ("second", "ss")]);

        let select = &preview.groups[0];
        assert_eq!(
            (select.kind.as_str(), select.now.as_deref()),
            ("select", Some("second"))
        );
        assert_eq!(
            select.all.as_deref(),
            Some(&["first".to_string(), "second".to_string()][..])
        );

        let auto = &preview.groups[1];
        assert_eq!((auto.kind.as_str(), auto.now.as_deref()), ("url-test", None));
        assert_eq!(
            auto.test_url.as_deref(),
            Some("https://cp.cloudflare.com/generate_204")
        );

        let hidden = &preview.groups[2];
        assert!(hidden.hidden);
        assert_eq!(
            hidden.now.as_deref(),
            Some("first"),
            "a select group without a stored pick falls back to its first member"
        );
    }

    #[test]
    fn preview_proxy_groups_tolerates_empty_sections_and_rejects_non_mappings() {
        let empty = preview_proxy_groups("rules:\n  - MATCH,DIRECT\n", &BTreeMap::new()).unwrap();
        assert!(empty.groups.is_empty());
        assert!(empty.nodes.is_empty());
        assert!(empty.order.is_empty());
        assert!(preview_proxy_groups("- just\n- a list\n", &BTreeMap::new()).is_err());
    }
}
