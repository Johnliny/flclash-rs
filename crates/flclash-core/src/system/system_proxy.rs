//! GNOME system proxy integration through `gsettings`.
//!
//! Enabling the system proxy saves the current GNOME proxy configuration to
//! `$config_dir/system_proxy_backup.json` (once — re-enabling never overwrites
//! an existing backup), then switches `org.gnome.system.proxy` to manual mode
//! pointing HTTP/HTTPS/SOCKS at the local mixed port. Disabling restores the
//! saved configuration (or turns the proxy off and clears the managed keys
//! when no backup exists).
//!
//! The module only depends on the `gsettings` CLI; every read/write goes
//! through the small [`ProxyBackend`] trait so the backup/restore logic can be
//! unit-tested without touching the live desktop.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::error::{CoreError, Result};
use crate::paths::Paths;

const SCHEMA: &str = "org.gnome.system.proxy";
const HTTP_SCHEMA: &str = "org.gnome.system.proxy.http";
const HTTPS_SCHEMA: &str = "org.gnome.system.proxy.https";
const SOCKS_SCHEMA: &str = "org.gnome.system.proxy.socks";

const MODE: &str = "mode";
const IGNORE_HOSTS: &str = "ignore-hosts";
const USE_SAME_PROXY: &str = "use-same-proxy";
const HOST: &str = "host";
const PORT: &str = "port";

const MODE_MANUAL: &str = "manual";
const MODE_NONE: &str = "none";

/// Host the desktop proxy is pointed at while FlClash RS is in charge.
const LOOPBACK_HOST: &str = "127.0.0.1";

/// Name of the backup file stored in `paths.config_dir`.
pub const BACKUP_FILE_NAME: &str = "system_proxy_backup.json";

/// `ignore-hosts` applied while FlClash RS manages the system proxy: loopback,
/// link-local and private ranges bypass the proxy.
pub const DEFAULT_IGNORE_HOSTS: [&str; 7] = [
    "localhost",
    "127.0.0.0/8",
    "::1",
    "*.local",
    "10.0.0.0/8",
    "172.16.0.0/12",
    "192.168.0.0/16",
];

/// `ignore-hosts` value the GNOME schema resets to (used when clearing
/// settings without a backup).
const SCHEMA_DEFAULT_IGNORE_HOSTS: [&str; 3] = ["localhost", "127.0.0.0/8", "::1"];

const BACKUP_VERSION: u32 = 1;

type BackendResult<T> = std::result::Result<T, String>;

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Whether the GNOME proxy schema can be reached through `gsettings`.
pub fn is_supported() -> bool {
    match Command::new("gsettings")
        .args(["list-keys", SCHEMA])
        .output()
    {
        Ok(output) => output.status.success(),
        Err(_) => false,
    }
}

/// Whether the desktop proxy currently points at the local mixed port in
/// manual mode.
pub fn is_enabled() -> bool {
    is_enabled_with(&GsettingsBackend)
}

/// Point the GNOME system proxy at `host:port` (manual mode).
///
/// The previous proxy configuration is saved to the backup file before the
/// first modification; enabling twice keeps the original backup. On failure
/// the original state is restored best-effort and the error is returned.
pub fn enable(paths: &Paths, host: &str, port: u16) -> Result<()> {
    if !is_supported() {
        return Err(CoreError::other(
            "GNOME system proxy (gsettings) is not available on this system",
        ));
    }
    enable_with(paths, host, port, &GsettingsBackend)
}

/// Turn the GNOME system proxy off, restoring the saved configuration when a
/// backup exists. Without a backup the proxy is switched off and the managed
/// keys are cleared.
pub fn disable(paths: &Paths) -> Result<()> {
    if !is_supported() {
        eprintln!("[flclash] system proxy: gsettings is not available; nothing to disable");
        return Ok(());
    }
    disable_with(paths, &GsettingsBackend)
}

/// Restore the saved configuration, if any. Used on startup/quit as a
/// best-effort safety net; a no-op when no backup exists.
pub fn restore_backup(paths: &Paths) -> Result<()> {
    if !is_supported() {
        return Ok(());
    }
    if !backup_path(paths).is_file() {
        return Ok(());
    }
    restore_backup_with(paths, &GsettingsBackend)
}

// ---------------------------------------------------------------------------
// Backup data model
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ProxyEndpoint {
    host: String,
    port: u16,
}

/// The subset of GNOME proxy settings FlClash RS reads and writes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ProxySnapshot {
    #[serde(default = "backup_version")]
    version: u32,
    mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ignore_hosts: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    use_same_proxy: Option<bool>,
    http: ProxyEndpoint,
    https: ProxyEndpoint,
    socks: ProxyEndpoint,
}

fn backup_version() -> u32 {
    BACKUP_VERSION
}

// ---------------------------------------------------------------------------
// gsettings backend
// ---------------------------------------------------------------------------

/// Thin abstraction over `gsettings get` / `gsettings set`, so the
/// backup/restore logic can be exercised with an in-memory fake.
trait ProxyBackend {
    /// `gsettings get <schema> <key>` — returns the raw GVariant text.
    fn get(&self, schema: &str, key: &str) -> BackendResult<String>;
    /// `gsettings set <schema> <key> <value>` — `value` is GVariant text.
    fn set(&self, schema: &str, key: &str, value: &str) -> BackendResult<()>;
}

/// Real backend that shells out to the `gsettings` CLI.
struct GsettingsBackend;

impl GsettingsBackend {
    fn run(&self, args: &[&str]) -> BackendResult<String> {
        let output = Command::new("gsettings")
            .args(args)
            .output()
            .map_err(|err| format!("failed to run gsettings: {err}"))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!(
                "gsettings {} failed: {}",
                args.join(" "),
                stderr.trim()
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }
}

impl ProxyBackend for GsettingsBackend {
    fn get(&self, schema: &str, key: &str) -> BackendResult<String> {
        self.run(&["get", schema, key])
    }

    fn set(&self, schema: &str, key: &str, value: &str) -> BackendResult<()> {
        self.run(&["set", schema, key, value]).map(|_| ())
    }
}

// ---------------------------------------------------------------------------
// GVariant text helpers
// ---------------------------------------------------------------------------

fn unescape_gvariant_string(inner: &str) -> String {
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('\\') => out.push('\\'),
            Some('\'') => out.push('\''),
            Some('"') => out.push('"'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// Parse a GVariant string literal as printed by `gsettings get` (e.g. `'none'`).
fn parse_gvariant_string(raw: &str) -> Option<String> {
    let text = raw.trim();
    let inner = text
        .strip_prefix('\'')
        .and_then(|rest| rest.strip_suffix('\''))
        .or_else(|| {
            text.strip_prefix('"')
                .and_then(|rest| rest.strip_suffix('"'))
        })?;
    Some(unescape_gvariant_string(inner))
}

/// Format a string as GVariant text (`'value'`), escaping what GVariant needs.
fn format_gvariant_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('\'');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

/// Parse a GVariant array of strings as printed by `gsettings get`, e.g.
/// `['localhost', '127.0.0.1']`. Handles the `@as []` empty-array annotation.
fn parse_gvariant_str_array(raw: &str) -> Option<Vec<String>> {
    let text = raw.trim();
    let start = text.find('[')?;
    let end = text.rfind(']')?;
    if start > end || !text[end + 1..].trim().is_empty() {
        return None;
    }
    let inner = &text[start + 1..end];
    let mut items = Vec::new();
    let mut chars = inner.chars().peekable();
    loop {
        while let Some(&ch) = chars.peek() {
            if ch.is_whitespace() || ch == ',' {
                chars.next();
            } else {
                break;
            }
        }
        let Some(&quote) = chars.peek() else {
            break;
        };
        if quote != '\'' && quote != '"' {
            return None;
        }
        chars.next();
        let mut item = String::new();
        let mut closed = false;
        while let Some(ch) = chars.next() {
            if ch == quote {
                closed = true;
                break;
            }
            if ch == '\\' {
                match chars.next() {
                    Some('n') => item.push('\n'),
                    Some('t') => item.push('\t'),
                    Some('r') => item.push('\r'),
                    Some('\\') => item.push('\\'),
                    Some(other) if other == quote => item.push(other),
                    Some(other) => {
                        item.push('\\');
                        item.push(other);
                    }
                    None => return None,
                }
            } else {
                item.push(ch);
            }
        }
        if !closed {
            return None;
        }
        items.push(item);
    }
    Some(items)
}

/// Format a list of strings as GVariant text: `['a', 'b']`.
fn format_gvariant_str_array<S: AsRef<str>>(items: &[S]) -> String {
    let mut out = String::from("[");
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            out.push_str(", ");
        }
        out.push_str(&format_gvariant_string(item.as_ref()));
    }
    out.push(']');
    out
}

fn get_string(backend: &dyn ProxyBackend, schema: &str, key: &str) -> BackendResult<String> {
    let raw = backend.get(schema, key)?;
    parse_gvariant_string(&raw)
        .ok_or_else(|| format!("unexpected gsettings value for {schema} {key}: {raw}"))
}

fn get_bool(backend: &dyn ProxyBackend, schema: &str, key: &str) -> BackendResult<bool> {
    let raw = backend.get(schema, key)?;
    match raw.trim() {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(format!(
            "unexpected gsettings boolean for {schema} {key}: {other}"
        )),
    }
}

fn get_port(backend: &dyn ProxyBackend, schema: &str, key: &str) -> BackendResult<u16> {
    let raw = backend.get(schema, key)?;
    let text = raw.trim();
    let text = text
        .strip_prefix("uint16 ")
        .or_else(|| text.strip_prefix("uint32 "))
        .or_else(|| text.strip_prefix("int32 "))
        .unwrap_or(text);
    text.parse::<u16>()
        .map_err(|_| format!("unexpected gsettings port for {schema} {key}: {raw}"))
}

fn get_str_array(
    backend: &dyn ProxyBackend,
    schema: &str,
    key: &str,
) -> BackendResult<Vec<String>> {
    let raw = backend.get(schema, key)?;
    parse_gvariant_str_array(&raw)
        .ok_or_else(|| format!("unexpected gsettings string array for {schema} {key}: {raw}"))
}

// ---------------------------------------------------------------------------
// Core logic (backend-agnostic)
// ---------------------------------------------------------------------------

fn backup_path(paths: &Paths) -> PathBuf {
    paths.config_dir.join(BACKUP_FILE_NAME)
}

/// Load and validate the backup file. Returns `None` when the file is missing,
/// unreadable or has an unsupported version.
fn load_backup(path: &Path) -> Option<ProxySnapshot> {
    let raw = std::fs::read_to_string(path).ok()?;
    match serde_json::from_str::<ProxySnapshot>(&raw) {
        Ok(snapshot) if snapshot.version == BACKUP_VERSION => Some(snapshot),
        Ok(snapshot) => {
            eprintln!(
                "[flclash] ignoring system proxy backup with unsupported version {} at {}",
                snapshot.version,
                path.display()
            );
            None
        }
        Err(err) => {
            eprintln!(
                "[flclash] system proxy backup at {} is unreadable: {err}",
                path.display()
            );
            None
        }
    }
}

fn write_backup(path: &Path, snapshot: &ProxySnapshot) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let json = serde_json::to_string_pretty(snapshot)?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, json.as_bytes())?;
    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(err) => {
            let _ = std::fs::remove_file(&tmp);
            Err(err.into())
        }
    }
}

/// Remove the backup file; a missing file counts as success.
fn remove_backup_file(path: &Path) -> bool {
    match std::fs::remove_file(path) {
        Ok(()) => true,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => true,
        Err(err) => {
            eprintln!(
                "[flclash] could not remove system proxy backup {}: {err}",
                path.display()
            );
            false
        }
    }
}

/// Read the current proxy configuration. Only the keys FlClash RS modifies are
/// captured; `mode` and the three endpoints are mandatory.
fn capture_snapshot(backend: &dyn ProxyBackend) -> BackendResult<ProxySnapshot> {
    let mode = get_string(backend, SCHEMA, MODE)?;
    let http = ProxyEndpoint {
        host: get_string(backend, HTTP_SCHEMA, HOST)?,
        port: get_port(backend, HTTP_SCHEMA, PORT)?,
    };
    let https = ProxyEndpoint {
        host: get_string(backend, HTTPS_SCHEMA, HOST)?,
        port: get_port(backend, HTTPS_SCHEMA, PORT)?,
    };
    let socks = ProxyEndpoint {
        host: get_string(backend, SOCKS_SCHEMA, HOST)?,
        port: get_port(backend, SOCKS_SCHEMA, PORT)?,
    };
    // These two are restored when readable but must not block the backup.
    let ignore_hosts = get_str_array(backend, SCHEMA, IGNORE_HOSTS).ok();
    let use_same_proxy = get_bool(backend, SCHEMA, USE_SAME_PROXY).ok();
    Ok(ProxySnapshot {
        version: BACKUP_VERSION,
        mode,
        ignore_hosts,
        use_same_proxy,
        http,
        https,
        socks,
    })
}

/// Point the desktop at `host:port` in manual mode.
fn apply_proxy_settings(backend: &dyn ProxyBackend, host: &str, port: u16) -> BackendResult<()> {
    let host_value = format_gvariant_string(host);
    let port_value = port.to_string();
    backend.set(
        SCHEMA,
        IGNORE_HOSTS,
        &format_gvariant_str_array(&DEFAULT_IGNORE_HOSTS),
    )?;
    for schema in [HTTP_SCHEMA, HTTPS_SCHEMA, SOCKS_SCHEMA] {
        backend.set(schema, HOST, &host_value)?;
        backend.set(schema, PORT, &port_value)?;
    }
    // Switch to manual mode last, once every endpoint is in place.
    backend.set(SCHEMA, MODE, &format_gvariant_string(MODE_MANUAL))?;
    Ok(())
}

/// Restore a snapshot. Switches the desktop proxy off first so a partial
/// failure never leaves it pointing at a dead local port, then writes the
/// saved keys and finally the saved mode. Returns the first error encountered
/// but keeps going so as much state as possible is restored.
fn restore_snapshot(backend: &dyn ProxyBackend, snapshot: &ProxySnapshot) -> BackendResult<()> {
    let mut first_error: Option<String> = None;
    let mut step = |result: BackendResult<()>| {
        if let Err(err) = result {
            if first_error.is_none() {
                first_error = Some(err);
            }
        }
    };
    step(backend.set(SCHEMA, MODE, &format_gvariant_string(MODE_NONE)));
    if let Some(hosts) = &snapshot.ignore_hosts {
        step(backend.set(SCHEMA, IGNORE_HOSTS, &format_gvariant_str_array(hosts)));
    }
    if let Some(use_same) = snapshot.use_same_proxy {
        step(backend.set(
            SCHEMA,
            USE_SAME_PROXY,
            if use_same { "true" } else { "false" },
        ));
    }
    step(backend.set(
        HTTP_SCHEMA,
        HOST,
        &format_gvariant_string(&snapshot.http.host),
    ));
    step(backend.set(HTTP_SCHEMA, PORT, &snapshot.http.port.to_string()));
    step(backend.set(
        HTTPS_SCHEMA,
        HOST,
        &format_gvariant_string(&snapshot.https.host),
    ));
    step(backend.set(HTTPS_SCHEMA, PORT, &snapshot.https.port.to_string()));
    step(backend.set(
        SOCKS_SCHEMA,
        HOST,
        &format_gvariant_string(&snapshot.socks.host),
    ));
    step(backend.set(SOCKS_SCHEMA, PORT, &snapshot.socks.port.to_string()));
    step(backend.set(SCHEMA, MODE, &format_gvariant_string(&snapshot.mode)));
    match first_error {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

/// Turn the proxy off and clear the keys FlClash RS manages (no backup case).
fn clear_proxy_settings(backend: &dyn ProxyBackend) -> BackendResult<()> {
    let mut first_error: Option<String> = None;
    let mut step = |result: BackendResult<()>| {
        if let Err(err) = result {
            if first_error.is_none() {
                first_error = Some(err);
            }
        }
    };
    step(backend.set(SCHEMA, MODE, &format_gvariant_string(MODE_NONE)));
    step(backend.set(
        SCHEMA,
        IGNORE_HOSTS,
        &format_gvariant_str_array(&SCHEMA_DEFAULT_IGNORE_HOSTS),
    ));
    for schema in [HTTP_SCHEMA, HTTPS_SCHEMA, SOCKS_SCHEMA] {
        step(backend.set(schema, HOST, "''"));
        step(backend.set(schema, PORT, "0"));
    }
    match first_error {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

fn enable_with(paths: &Paths, host: &str, port: u16, backend: &dyn ProxyBackend) -> Result<()> {
    if host.contains(['\n', '\r', '\0']) {
        return Err(CoreError::other(
            "system proxy host contains control characters",
        ));
    }
    let host = host.trim();
    if host.is_empty() {
        return Err(CoreError::other("system proxy host must not be empty"));
    }

    let backup_file = backup_path(paths);
    let existing_backup = load_backup(&backup_file);
    if backup_file.is_file() && existing_backup.is_none() {
        // Never silently overwrite a backup we cannot read: keep it aside for
        // manual recovery, then take a fresh snapshot.
        let corrupt = backup_file.with_extension("json.corrupt");
        eprintln!(
            "[flclash] existing system proxy backup is unreadable; moving it to {}",
            corrupt.display()
        );
        std::fs::rename(&backup_file, &corrupt).map_err(|err| {
            CoreError::other(format!(
                "existing system proxy backup is unreadable and could not be moved aside: {err}"
            ))
        })?;
    }

    // Save the pre-enable state once. A second enable reuses the original
    // backup so the user's real configuration is never lost.
    let snapshot = match existing_backup {
        Some(snapshot) => snapshot,
        None => {
            let snapshot = capture_snapshot(backend).map_err(CoreError::other)?;
            write_backup(&backup_file, &snapshot)?;
            snapshot
        }
    };

    match apply_proxy_settings(backend, host, port) {
        Ok(()) => Ok(()),
        Err(err) => {
            // Roll back so a partial failure never leaves the desktop proxied.
            match restore_snapshot(backend, &snapshot) {
                Ok(()) => {
                    let _ = remove_backup_file(&backup_file);
                }
                Err(rollback_err) => {
                    eprintln!(
                        "[flclash] system proxy rollback failed: {rollback_err}; backup kept at {}",
                        backup_file.display()
                    );
                }
            }
            Err(CoreError::other(format!(
                "failed to enable system proxy: {err}"
            )))
        }
    }
}

fn disable_with(paths: &Paths, backend: &dyn ProxyBackend) -> Result<()> {
    let backup_file = backup_path(paths);
    match load_backup(&backup_file) {
        Some(snapshot) => match restore_snapshot(backend, &snapshot) {
            Ok(()) => {
                let _ = remove_backup_file(&backup_file);
                Ok(())
            }
            Err(err) => Err(CoreError::other(format!(
                "failed to restore system proxy settings: {err}"
            ))),
        },
        None => {
            // No usable backup: switch the proxy off and clear what we manage.
            let result = clear_proxy_settings(backend);
            if backup_file.is_file() && result.is_ok() {
                let _ = remove_backup_file(&backup_file);
            }
            result.map_err(|err| CoreError::other(format!("failed to disable system proxy: {err}")))
        }
    }
}

fn restore_backup_with(paths: &Paths, backend: &dyn ProxyBackend) -> Result<()> {
    let backup_file = backup_path(paths);
    if !backup_file.is_file() {
        return Ok(());
    }
    match load_backup(&backup_file) {
        Some(snapshot) => match restore_snapshot(backend, &snapshot) {
            Ok(()) => {
                let _ = remove_backup_file(&backup_file);
                Ok(())
            }
            Err(err) => Err(CoreError::other(format!(
                "failed to restore system proxy settings: {err}"
            ))),
        },
        None => {
            eprintln!(
                "[flclash] system proxy backup is unreadable; disabling the system proxy instead"
            );
            let result = clear_proxy_settings(backend);
            if result.is_ok() {
                let _ = remove_backup_file(&backup_file);
            }
            result.map_err(|err| {
                CoreError::other(format!("failed to restore system proxy settings: {err}"))
            })
        }
    }
}

fn is_enabled_with(backend: &dyn ProxyBackend) -> bool {
    let Ok(mode) = get_string(backend, SCHEMA, MODE) else {
        return false;
    };
    if mode != MODE_MANUAL {
        return false;
    }
    matches!(get_string(backend, HTTP_SCHEMA, HOST), Ok(host) if host == LOOPBACK_HOST)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::{HashMap, HashSet};

    /// In-memory `gsettings` double. Values are stored exactly as `gsettings
    /// get` would print them (GVariant text), so formatting/parsing is
    /// exercised end-to-end.
    #[derive(Default)]
    struct FakeBackend {
        values: RefCell<HashMap<(String, String), String>>,
        /// Keys whose `set` always fails (simulates a persistent desktop fault).
        fail_set: RefCell<HashSet<(String, String)>>,
        /// Keys whose `set` fails once (simulates a transient fault such as a
        /// locked dconf).
        fail_once: RefCell<HashSet<(String, String)>>,
    }

    impl FakeBackend {
        fn new(initial: &[(&str, &str, &str)]) -> Self {
            let backend = FakeBackend::default();
            for (schema, key, value) in initial {
                backend.set_raw(schema, key, value);
            }
            backend
        }

        fn set_raw(&self, schema: &str, key: &str, value: &str) {
            self.values
                .borrow_mut()
                .insert((schema.to_string(), key.to_string()), value.to_string());
        }

        fn raw(&self, schema: &str, key: &str) -> Option<String> {
            self.values
                .borrow()
                .get(&(schema.to_string(), key.to_string()))
                .cloned()
        }

        /// Make every following `set` of `schema`/`key` fail.
        fn fail_on(&self, schema: &str, key: &str) {
            self.fail_set
                .borrow_mut()
                .insert((schema.to_string(), key.to_string()));
        }

        /// Make only the next `set` of `schema`/`key` fail.
        fn fail_once(&self, schema: &str, key: &str) {
            self.fail_once
                .borrow_mut()
                .insert((schema.to_string(), key.to_string()));
        }

        fn clear_failures(&self) {
            self.fail_set.borrow_mut().clear();
            self.fail_once.borrow_mut().clear();
        }

        /// Snapshot every stored key, for exact-state comparisons.
        fn dump(&self) -> HashMap<(String, String), String> {
            self.values.borrow().clone()
        }
    }

    impl ProxyBackend for FakeBackend {
        fn get(&self, schema: &str, key: &str) -> BackendResult<String> {
            self.raw(schema, key)
                .ok_or_else(|| format!("no such key: {schema} {key}"))
        }

        fn set(&self, schema: &str, key: &str, value: &str) -> BackendResult<()> {
            let id = (schema.to_string(), key.to_string());
            if self.fail_once.borrow_mut().remove(&id) || self.fail_set.borrow().contains(&id) {
                return Err(format!("injected failure setting {schema} {key}"));
            }
            self.set_raw(schema, key, value);
            Ok(())
        }
    }

    /// GNOME proxy state resembling a real desktop: proxy off, but stale
    /// 127.0.0.1:7897 endpoints and custom ignore-hosts present.
    fn desktop_state() -> Vec<(&'static str, &'static str, &'static str)> {
        vec![
            (SCHEMA, MODE, "'none'"),
            (
                SCHEMA,
                IGNORE_HOSTS,
                "['localhost', '127.0.0.1', '192.168.0.0/16', '10.0.0.0/8', '172.16.0.0/12', '::1']",
            ),
            (SCHEMA, USE_SAME_PROXY, "true"),
            (HTTP_SCHEMA, HOST, "'127.0.0.1'"),
            (HTTP_SCHEMA, PORT, "7897"),
            (HTTPS_SCHEMA, HOST, "'127.0.0.1'"),
            (HTTPS_SCHEMA, PORT, "7897"),
            (SOCKS_SCHEMA, HOST, "'127.0.0.1'"),
            (SOCKS_SCHEMA, PORT, "7897"),
        ]
    }

    fn test_paths() -> (tempfile::TempDir, Paths) {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut paths = Paths::discover();
        paths.config_dir = dir.path().join("config");
        (dir, paths)
    }

    fn backup_json(paths: &Paths) -> ProxySnapshot {
        let raw = std::fs::read_to_string(backup_path(paths)).expect("backup file should exist");
        serde_json::from_str(&raw).expect("backup should be valid json")
    }

    // --- GVariant helpers -------------------------------------------------

    #[test]
    fn gvariant_string_roundtrip() {
        for value in [
            "none",
            "manual",
            "127.0.0.1",
            "",
            "a b",
            "a'b",
            "a\\b",
            "a\nb",
            "中文",
        ] {
            let formatted = format_gvariant_string(value);
            assert_eq!(
                parse_gvariant_string(&formatted).as_deref(),
                Some(value),
                "roundtrip failed for {value:?} (formatted {formatted:?})"
            );
        }
        assert_eq!(format_gvariant_string("none"), "'none'");
        assert_eq!(format_gvariant_string(""), "''");
        assert_eq!(format_gvariant_string("a'b"), "'a\\'b'");
        assert_eq!(parse_gvariant_string("'none'"), Some("none".to_string()));
        assert_eq!(
            parse_gvariant_string("  'manual'  "),
            Some("manual".to_string())
        );
        assert_eq!(
            parse_gvariant_string("\"quoted\""),
            Some("quoted".to_string())
        );
        assert_eq!(
            parse_gvariant_string("none"),
            None,
            "unquoted is not a string literal"
        );
        assert_eq!(parse_gvariant_string("7897"), None);
        assert_eq!(parse_gvariant_string(""), None);
    }

    #[test]
    fn gvariant_string_array_roundtrip() {
        let items = [
            "localhost",
            "127.0.0.0/8",
            "::1",
            "*.local",
            "a'b",
            "a\\b",
            "a b",
        ];
        let formatted = format_gvariant_str_array(&items);
        assert_eq!(
            formatted,
            "['localhost', '127.0.0.0/8', '::1', '*.local', 'a\\'b', 'a\\\\b', 'a b']"
        );
        let parsed = parse_gvariant_str_array(&formatted).expect("parse");
        assert_eq!(parsed, items);

        assert_eq!(parse_gvariant_str_array("[]"), Some(vec![]));
        assert_eq!(parse_gvariant_str_array("@as []"), Some(vec![]));
        assert_eq!(
            parse_gvariant_str_array("  ['localhost', '127.0.0.1']  "),
            Some(vec!["localhost".to_string(), "127.0.0.1".to_string()])
        );
        assert_eq!(
            parse_gvariant_str_array("['a', 'b',]"),
            Some(vec!["a".to_string(), "b".to_string()])
        );
        assert_eq!(parse_gvariant_str_array("['a', 1]"), None);
        assert_eq!(parse_gvariant_str_array("['unterminated]"), None);
        assert_eq!(parse_gvariant_str_array("not-an-array"), None);
        assert_eq!(parse_gvariant_str_array("['a'] trailing"), None);
    }

    #[test]
    fn gvariant_scalar_parsing() {
        let backend = FakeBackend::new(&[
            (SCHEMA, MODE, "'manual'"),
            (HTTP_SCHEMA, HOST, "'127.0.0.1'"),
            (HTTP_SCHEMA, PORT, "7897"),
            (HTTPS_SCHEMA, PORT, "uint32 8080"),
            (SCHEMA, USE_SAME_PROXY, "true"),
            (SOCKS_SCHEMA, PORT, "not-a-number"),
        ]);
        assert_eq!(get_string(&backend, SCHEMA, MODE).as_deref(), Ok("manual"));
        assert_eq!(
            get_string(&backend, HTTP_SCHEMA, HOST).as_deref(),
            Ok("127.0.0.1")
        );
        assert_eq!(get_port(&backend, HTTP_SCHEMA, PORT), Ok(7897));
        assert_eq!(get_port(&backend, HTTPS_SCHEMA, PORT), Ok(8080));
        assert_eq!(get_bool(&backend, SCHEMA, USE_SAME_PROXY), Ok(true));
        assert!(get_port(&backend, SOCKS_SCHEMA, PORT).is_err());
        assert!(get_bool(&backend, SCHEMA, MODE).is_err());
        assert!(
            get_string(&backend, SOCKS_SCHEMA, HOST).is_err(),
            "missing key"
        );
    }

    // --- enable / backup --------------------------------------------------

    #[test]
    fn enable_points_desktop_at_the_local_port_and_saves_backup() {
        let fake = FakeBackend::new(&desktop_state());
        let (_dir, paths) = test_paths();
        assert!(!is_enabled_with(&fake), "proxy is off before enable");

        enable_with(&paths, "127.0.0.1", 7890, &fake).expect("enable");

        assert!(is_enabled_with(&fake));
        assert_eq!(fake.raw(SCHEMA, MODE).as_deref(), Some("'manual'"));
        assert_eq!(
            fake.raw(SCHEMA, IGNORE_HOSTS),
            Some(format_gvariant_str_array(&DEFAULT_IGNORE_HOSTS))
        );
        for schema in [HTTP_SCHEMA, HTTPS_SCHEMA, SOCKS_SCHEMA] {
            assert_eq!(fake.raw(schema, HOST).as_deref(), Some("'127.0.0.1'"));
            assert_eq!(fake.raw(schema, PORT).as_deref(), Some("7890"));
        }
        // The original use-same-proxy value is left untouched.
        assert_eq!(fake.raw(SCHEMA, USE_SAME_PROXY).as_deref(), Some("true"));

        let backup = backup_json(&paths);
        assert_eq!(backup.version, BACKUP_VERSION);
        assert_eq!(backup.mode, "none");
        assert_eq!(
            backup.ignore_hosts,
            Some(vec![
                "localhost".to_string(),
                "127.0.0.1".to_string(),
                "192.168.0.0/16".to_string(),
                "10.0.0.0/8".to_string(),
                "172.16.0.0/12".to_string(),
                "::1".to_string(),
            ])
        );
        assert_eq!(backup.use_same_proxy, Some(true));
        assert_eq!(
            backup.http,
            ProxyEndpoint {
                host: "127.0.0.1".to_string(),
                port: 7897
            }
        );
        assert_eq!(backup.https, backup.http);
        assert_eq!(backup.socks, backup.http);
    }

    #[test]
    fn enable_twice_keeps_the_original_backup_and_applies_the_new_port() {
        let fake = FakeBackend::new(&desktop_state());
        let (_dir, paths) = test_paths();
        enable_with(&paths, "127.0.0.1", 7890, &fake).expect("first enable");
        let original_backup = std::fs::read(backup_path(&paths)).expect("backup");
        let original_snapshot = backup_json(&paths);

        enable_with(&paths, "127.0.0.1", 7891, &fake).expect("second enable");

        assert_eq!(
            std::fs::read(backup_path(&paths)).expect("backup"),
            original_backup,
            "re-enabling must not overwrite the original backup"
        );
        assert_eq!(backup_json(&paths), original_snapshot);
        for schema in [HTTP_SCHEMA, HTTPS_SCHEMA, SOCKS_SCHEMA] {
            assert_eq!(fake.raw(schema, PORT).as_deref(), Some("7891"));
        }
        assert!(is_enabled_with(&fake));
    }

    #[test]
    fn disable_restores_exactly_the_original_state() {
        let initial = desktop_state();
        let fake = FakeBackend::new(&initial);
        let before = fake.dump();
        let (_dir, paths) = test_paths();

        enable_with(&paths, "127.0.0.1", 7890, &fake).expect("enable");
        assert_ne!(fake.dump(), before, "enable must change the desktop state");

        disable_with(&paths, &fake).expect("disable");
        assert_eq!(
            fake.dump(),
            before,
            "disable must restore every key exactly"
        );
        assert!(!backup_path(&paths).exists(), "backup must be consumed");
        assert!(!is_enabled_with(&fake));
    }

    #[test]
    fn disable_without_backup_turns_the_proxy_off_and_clears_managed_keys() {
        let fake = FakeBackend::new(&[
            (SCHEMA, MODE, "'manual'"),
            (
                SCHEMA,
                IGNORE_HOSTS,
                &format_gvariant_str_array(&DEFAULT_IGNORE_HOSTS),
            ),
            (SCHEMA, USE_SAME_PROXY, "false"),
            (HTTP_SCHEMA, HOST, "'127.0.0.1'"),
            (HTTP_SCHEMA, PORT, "7890"),
            (HTTPS_SCHEMA, HOST, "'127.0.0.1'"),
            (HTTPS_SCHEMA, PORT, "7890"),
            (SOCKS_SCHEMA, HOST, "'127.0.0.1'"),
            (SOCKS_SCHEMA, PORT, "7890"),
        ]);
        let (_dir, paths) = test_paths();
        assert!(!backup_path(&paths).exists());

        disable_with(&paths, &fake).expect("disable without backup");

        assert_eq!(fake.raw(SCHEMA, MODE).as_deref(), Some("'none'"));
        assert_eq!(
            fake.raw(SCHEMA, IGNORE_HOSTS),
            Some(format_gvariant_str_array(&SCHEMA_DEFAULT_IGNORE_HOSTS))
        );
        for schema in [HTTP_SCHEMA, HTTPS_SCHEMA, SOCKS_SCHEMA] {
            assert_eq!(fake.raw(schema, HOST).as_deref(), Some("''"));
            assert_eq!(fake.raw(schema, PORT).as_deref(), Some("0"));
        }
        // Unmanaged keys stay as they were.
        assert_eq!(fake.raw(SCHEMA, USE_SAME_PROXY).as_deref(), Some("false"));
        assert!(!is_enabled_with(&fake));
    }

    #[test]
    fn enable_rejects_an_empty_or_control_character_host() {
        let fake = FakeBackend::new(&desktop_state());
        let before = fake.dump();
        let (_dir, paths) = test_paths();
        assert!(enable_with(&paths, "", 7890, &fake).is_err());
        assert!(enable_with(&paths, "   ", 7890, &fake).is_err());
        assert!(enable_with(&paths, "127.0.0.1\n", 7890, &fake).is_err());
        assert_eq!(
            fake.dump(),
            before,
            "rejected calls must not touch the desktop"
        );
        assert!(
            !backup_path(&paths).exists(),
            "rejected calls must not write a backup"
        );
    }

    // --- restore_backup ---------------------------------------------------

    #[test]
    fn restore_backup_is_a_noop_without_a_backup_file() {
        let fake = FakeBackend::new(&desktop_state());
        let before = fake.dump();
        let (_dir, paths) = test_paths();
        restore_backup_with(&paths, &fake).expect("restore without backup");
        assert_eq!(
            fake.dump(),
            before,
            "must not touch settings without a backup"
        );
    }

    #[test]
    fn restore_backup_restores_and_consumes_the_backup() {
        let initial = desktop_state();
        let fake = FakeBackend::new(&initial);
        let before = fake.dump();
        let (_dir, paths) = test_paths();

        enable_with(&paths, "127.0.0.1", 7890, &fake).expect("enable");
        restore_backup_with(&paths, &fake).expect("restore_backup");

        assert_eq!(fake.dump(), before);
        assert!(!backup_path(&paths).exists());
        assert!(!is_enabled_with(&fake));
    }

    #[test]
    fn restore_backup_handles_an_unreadable_backup_by_disabling_the_proxy() {
        let fake = FakeBackend::new(&desktop_state());
        let (_dir, paths) = test_paths();
        enable_with(&paths, "127.0.0.1", 7890, &fake).expect("enable");
        // Corrupt the backup after the fact.
        std::fs::write(backup_path(&paths), b"{ not json").expect("corrupt backup");

        restore_backup_with(&paths, &fake).expect("restore_backup with corrupt backup");

        assert_eq!(fake.raw(SCHEMA, MODE).as_deref(), Some("'none'"));
        assert_eq!(fake.raw(HTTP_SCHEMA, HOST).as_deref(), Some("''"));
        assert_eq!(fake.raw(HTTP_SCHEMA, PORT).as_deref(), Some("0"));
        assert!(
            !backup_path(&paths).exists(),
            "corrupt backup is removed after clearing"
        );
        assert!(!is_enabled_with(&fake));
    }

    // --- failure handling -------------------------------------------------

    #[test]
    fn enable_rolls_back_when_applying_settings_fails() {
        // Fail on the very last step (mode=manual): hosts/ports were already
        // written and must be rolled back to the original values.
        let initial = desktop_state();
        let fake = FakeBackend::new(&initial);
        let before = fake.dump();
        fake.fail_once(SCHEMA, MODE);
        let (_dir, paths) = test_paths();

        let err = enable_with(&paths, "127.0.0.1", 7890, &fake).expect_err("enable must fail");
        assert!(
            err.to_string().contains("failed to enable system proxy"),
            "unexpected error: {err}"
        );
        assert!(!is_enabled_with(&fake), "proxy must not be left enabled");
        // The injected failure is transient: rollback restores the original
        // state and removes the fresh backup.
        assert_eq!(
            fake.dump(),
            before,
            "rollback must restore the original state"
        );
        assert!(
            !backup_path(&paths).exists(),
            "fresh backup must be removed after rollback"
        );
    }

    #[test]
    fn enable_rolls_back_when_an_endpoint_write_fails() {
        let initial = desktop_state();
        let fake = FakeBackend::new(&initial);
        let before = fake.dump();
        fake.fail_once(SOCKS_SCHEMA, PORT);
        let (_dir, paths) = test_paths();

        let err = enable_with(&paths, "127.0.0.1", 7890, &fake).expect_err("enable must fail");
        assert!(
            err.to_string().contains("failed to enable system proxy"),
            "unexpected error: {err}"
        );
        assert_eq!(
            fake.dump(),
            before,
            "rollback must restore the original state"
        );
        assert!(!backup_path(&paths).exists());
    }

    #[test]
    fn enable_keeps_the_backup_for_retry_when_rollback_also_fails() {
        let initial = desktop_state();
        let fake = FakeBackend::new(&initial);
        fake.fail_on(SOCKS_SCHEMA, PORT);
        let (_dir, paths) = test_paths();

        assert!(enable_with(&paths, "127.0.0.1", 7890, &fake).is_err());
        assert!(
            backup_path(&paths).is_file(),
            "backup must be kept when rollback fails so a retry can restore the original state"
        );
        let backup = backup_json(&paths);
        assert_eq!(backup.mode, "none");
        assert_eq!(backup.socks.port, 7897);

        // Once the environment recovers, re-enabling reuses the kept backup.
        fake.clear_failures();
        enable_with(&paths, "127.0.0.1", 7890, &fake).expect("retry should succeed");
        assert!(is_enabled_with(&fake));
        disable_with(&paths, &fake).expect("disable after retry");
        assert_eq!(
            fake.raw(SCHEMA, MODE).as_deref(),
            Some("'none'"),
            "the original state must be restored from the preserved backup"
        );
        assert_eq!(fake.raw(SOCKS_SCHEMA, PORT).as_deref(), Some("7897"));
        assert_eq!(fake.raw(SOCKS_SCHEMA, HOST).as_deref(), Some("'127.0.0.1'"));
        assert!(!backup_path(&paths).exists());
    }

    // --- corrupt backup handling -----------------------------------------

    #[test]
    fn enable_moves_an_unreadable_backup_aside_before_taking_a_fresh_snapshot() {
        let initial = desktop_state();
        let fake = FakeBackend::new(&initial);
        let before = fake.dump();
        let (_dir, paths) = test_paths();
        std::fs::create_dir_all(&paths.config_dir).expect("config dir");
        std::fs::write(backup_path(&paths), b"garbage").expect("write corrupt backup");

        enable_with(&paths, "127.0.0.1", 7890, &fake).expect("enable");

        let corrupt = backup_path(&paths).with_extension("json.corrupt");
        assert_eq!(
            std::fs::read(&corrupt).expect("corrupt backup kept"),
            b"garbage"
        );
        let backup = backup_json(&paths);
        assert_eq!(backup.mode, "none");
        assert_eq!(backup.http.port, 7897);

        disable_with(&paths, &fake).expect("disable");
        assert_eq!(
            fake.dump(),
            before,
            "the fresh snapshot must restore the original state"
        );
        assert!(!backup_path(&paths).exists());
    }

    #[test]
    fn disable_clears_and_removes_an_unreadable_backup() {
        let fake = FakeBackend::new(&[
            (SCHEMA, MODE, "'manual'"),
            (
                SCHEMA,
                IGNORE_HOSTS,
                &format_gvariant_str_array(&DEFAULT_IGNORE_HOSTS),
            ),
            (HTTP_SCHEMA, HOST, "'127.0.0.1'"),
            (HTTP_SCHEMA, PORT, "7890"),
            (HTTPS_SCHEMA, HOST, "'127.0.0.1'"),
            (HTTPS_SCHEMA, PORT, "7890"),
            (SOCKS_SCHEMA, HOST, "'127.0.0.1'"),
            (SOCKS_SCHEMA, PORT, "7890"),
        ]);
        let (_dir, paths) = test_paths();
        std::fs::create_dir_all(&paths.config_dir).expect("config dir");
        std::fs::write(backup_path(&paths), b"garbage").expect("write corrupt backup");

        disable_with(&paths, &fake).expect("disable with corrupt backup");

        assert_eq!(fake.raw(SCHEMA, MODE).as_deref(), Some("'none'"));
        assert_eq!(fake.raw(HTTP_SCHEMA, HOST).as_deref(), Some("''"));
        assert!(
            !backup_path(&paths).exists(),
            "unreadable backup removed after clearing"
        );
        assert!(!is_enabled_with(&fake));
    }

    #[test]
    fn backup_with_an_unsupported_version_is_treated_as_unreadable() {
        let (_dir, paths) = test_paths();
        std::fs::create_dir_all(&paths.config_dir).expect("config dir");
        let snapshot = ProxySnapshot {
            version: 999,
            mode: "none".to_string(),
            ignore_hosts: None,
            use_same_proxy: None,
            http: ProxyEndpoint {
                host: "127.0.0.1".to_string(),
                port: 7897,
            },
            https: ProxyEndpoint {
                host: "127.0.0.1".to_string(),
                port: 7897,
            },
            socks: ProxyEndpoint {
                host: "127.0.0.1".to_string(),
                port: 7897,
            },
        };
        std::fs::write(
            backup_path(&paths),
            serde_json::to_string(&snapshot).expect("json"),
        )
        .expect("write backup");
        assert!(load_backup(&backup_path(&paths)).is_none());
    }

    #[test]
    fn minified_backup_without_optional_fields_loads_with_defaults() {
        let (_dir, paths) = test_paths();
        std::fs::create_dir_all(&paths.config_dir).expect("config dir");
        std::fs::write(
            backup_path(&paths),
            r#"{"mode":"none","http":{"host":"","port":0},"https":{"host":"","port":0},"socks":{"host":"","port":0}}"#,
        )
        .expect("write backup");
        let snapshot = load_backup(&backup_path(&paths)).expect("minimal backup should load");
        assert_eq!(snapshot.version, BACKUP_VERSION);
        assert_eq!(snapshot.mode, "none");
        assert_eq!(snapshot.ignore_hosts, None);
        assert_eq!(snapshot.use_same_proxy, None);
    }

    // --- is_enabled -------------------------------------------------------

    #[test]
    fn is_enabled_requires_manual_mode_and_a_loopback_http_host() {
        let manual_loopback = FakeBackend::new(&[
            (SCHEMA, MODE, "'manual'"),
            (HTTP_SCHEMA, HOST, "'127.0.0.1'"),
        ]);
        assert!(is_enabled_with(&manual_loopback));

        let none_loopback =
            FakeBackend::new(&[(SCHEMA, MODE, "'none'"), (HTTP_SCHEMA, HOST, "'127.0.0.1'")]);
        assert!(!is_enabled_with(&none_loopback));

        let manual_remote = FakeBackend::new(&[
            (SCHEMA, MODE, "'manual'"),
            (HTTP_SCHEMA, HOST, "'10.0.0.1'"),
        ]);
        assert!(!is_enabled_with(&manual_remote));

        let empty = FakeBackend::default();
        assert!(!is_enabled_with(&empty), "missing keys must not panic");
    }

    // --- live gsettings test ---------------------------------------------

    /// End-to-end test against the real GNOME gsettings backend. Ignored by
    /// default because it modifies the live desktop proxy configuration; it
    /// restores the original state even if an assertion fails. Run with:
    ///
    /// ```text
    /// cargo test -p flclash-core --lib system::system_proxy::tests::live_gsettings \
    ///     -- --ignored --nocapture
    /// ```
    #[test]
    #[ignore = "modifies the live GNOME system proxy settings; restores the original state afterwards"]
    fn live_gsettings_enable_disable_restores_original_state() {
        if !is_supported() {
            eprintln!("[live-test] gsettings system proxy schema unavailable; skipping");
            return;
        }
        let backend = GsettingsBackend;
        let original = match capture_snapshot(&backend) {
            Ok(snapshot) => snapshot,
            Err(err) => {
                eprintln!("[live-test] cannot read current proxy state ({err}); skipping");
                return;
            }
        };
        eprintln!("[live-test] original state: {original:?}");

        let tmp = tempfile::tempdir().expect("tempdir");
        let mut paths = Paths::discover();
        paths.config_dir = tmp.path().join("config");
        let backup_file = backup_path(&paths);
        std::fs::create_dir_all(&paths.config_dir).expect("config dir");
        let _ = std::fs::remove_file(&backup_file);

        struct RestoreOnDrop<'a> {
            backend: &'a GsettingsBackend,
            original: ProxySnapshot,
        }
        impl Drop for RestoreOnDrop<'_> {
            fn drop(&mut self) {
                match restore_snapshot(self.backend, &self.original) {
                    Ok(()) => eprintln!(
                        "[live-test] restored original proxy state (mode={})",
                        self.original.mode
                    ),
                    Err(err) => {
                        eprintln!("[live-test] FAILED to restore original proxy state: {err}")
                    }
                }
            }
        }
        let _guard = RestoreOnDrop {
            backend: &backend,
            original: original.clone(),
        };

        // --- enable ---
        enable(&paths, "127.0.0.1", 7890).expect("enable system proxy");
        assert!(is_enabled(), "is_enabled() must be true after enable");
        assert_eq!(get_string(&backend, SCHEMA, MODE).expect("mode"), "manual");
        assert_eq!(
            get_str_array(&backend, SCHEMA, IGNORE_HOSTS).expect("ignore-hosts"),
            DEFAULT_IGNORE_HOSTS.to_vec()
        );
        for schema in [HTTP_SCHEMA, HTTPS_SCHEMA, SOCKS_SCHEMA] {
            assert_eq!(
                get_string(&backend, schema, HOST).expect("host"),
                "127.0.0.1"
            );
            assert_eq!(get_port(&backend, schema, PORT).expect("port"), 7890);
        }
        let backup = load_backup(&backup_file).expect("backup written by enable");
        assert_eq!(
            backup.mode, original.mode,
            "backup must hold the pre-enable mode"
        );
        assert_eq!(backup.http, original.http);
        assert_eq!(backup.ignore_hosts, original.ignore_hosts);
        let backup_bytes = std::fs::read(&backup_file).expect("read backup");
        eprintln!("[live-test] enable verified: manual mode + 127.0.0.1:7890 + backup written");

        // --- enable again: backup preserved, new port applied ---
        enable(&paths, "127.0.0.1", 7891).expect("enable again");
        assert_eq!(
            std::fs::read(&backup_file).expect("read backup"),
            backup_bytes,
            "existing backup must not be overwritten"
        );
        for schema in [HTTP_SCHEMA, HTTPS_SCHEMA, SOCKS_SCHEMA] {
            assert_eq!(get_port(&backend, schema, PORT).expect("port"), 7891);
        }
        eprintln!("[live-test] re-enable verified: backup preserved, port updated to 7891");

        // --- restore_backup: original state exactly, backup consumed ---
        restore_backup(&paths).expect("restore_backup");
        assert!(
            !backup_file.exists(),
            "backup must be removed after restore"
        );
        assert!(
            !is_enabled(),
            "proxy must not be enabled after restore_backup"
        );
        assert_eq!(
            capture_snapshot(&backend).expect("capture after restore"),
            original,
            "restore_backup must reproduce the original state exactly"
        );
        eprintln!("[live-test] restore_backup verified: state matches original exactly");

        // --- enable + disable ---
        enable(&paths, "127.0.0.1", 7890).expect("enable (2)");
        assert!(is_enabled());
        disable(&paths).expect("disable");
        assert!(
            !backup_file.exists(),
            "backup must be removed after disable"
        );
        assert!(!is_enabled(), "proxy must not be enabled after disable");
        assert_eq!(
            capture_snapshot(&backend).expect("capture after disable"),
            original,
            "disable must reproduce the original state exactly"
        );
        eprintln!("[live-test] disable verified: state matches original exactly");

        // --- disable without backup: mode none + managed keys cleared ---
        disable(&paths).expect("disable without backup");
        assert_eq!(get_string(&backend, SCHEMA, MODE).expect("mode"), "none");
        for schema in [HTTP_SCHEMA, HTTPS_SCHEMA, SOCKS_SCHEMA] {
            assert_eq!(get_string(&backend, schema, HOST).expect("host"), "");
            assert_eq!(get_port(&backend, schema, PORT).expect("port"), 0);
        }
        assert_eq!(
            get_str_array(&backend, SCHEMA, IGNORE_HOSTS).expect("ignore-hosts"),
            SCHEMA_DEFAULT_IGNORE_HOSTS.to_vec()
        );
        eprintln!("[live-test] disable-without-backup verified: mode=none, endpoints cleared");

        // Explicitly restore the original state; the drop guard repeats this.
        restore_snapshot(&backend, &original).expect("final restore");
        assert_eq!(capture_snapshot(&backend).expect("final capture"), original);
        eprintln!(
            "[live-test] PASS: final state equals the original state (mode={})",
            original.mode
        );
    }
}
