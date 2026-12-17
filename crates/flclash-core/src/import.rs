//! One-time import of an existing FlClash installation.
//!
//! Owner: core-data (B). Implements `docs/CONTRACTS.md` §4.2:
//! [`import_from_flclash`].
//!
//! The FlClash data directory is treated as strictly read-only: the SQLite
//! database (plus its `-wal`/`-shm` companions) is copied into a private
//! temporary directory before being opened, and profile YAML files are copied
//! out. Nothing is ever written into the source directory.
//!
//! The source directory is `FLCLASH_SOURCE_DIR` when that environment variable
//! is set, otherwise the discovered FlClash data directory
//! ([`Paths::flclash_data_dir`]). The import is a no-op unless the store is
//! still on its first run and a source directory exists; a root (sudo) data
//! directory that only holds default settings can opt out of that guard via
//! [`import_from_flclash_with`] (`allow_existing`).

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rusqlite::types::Value as SqlValue;
use rusqlite::Connection;
use serde_json::Value;

use crate::error::{CoreError, Result};
use crate::model::*;
use crate::paths::Paths;
use crate::store::Store;

/// Environment variable that overrides the FlClash source directory (used by
/// tests and for unusual installations).
const SOURCE_DIR_ENV: &str = "FLCLASH_SOURCE_DIR";

/// Default URL-profile auto-update interval (24 hours), matching
/// [`Profile::default`].
const DEFAULT_UPDATE_INTERVAL_MS: u64 = 86_400_000;

/// FlClash database tables whose rows are not imported; a non-empty table
/// produces a user-visible warning.
const UNSUPPORTED_TABLES: [(&str, &str); 6] = [
    (
        "scripts",
        "FlClash script(s) were skipped (scripts are not supported)",
    ),
    (
        "rules",
        "custom rule(s) were skipped (custom rules are not supported)",
    ),
    (
        "proxy_groups",
        "custom proxy group(s) were skipped (custom groups are not supported)",
    ),
    (
        "clash_providers",
        "proxy provider(s) were skipped (providers are not supported)",
    ),
    (
        "custom_proxies",
        "custom proxy(ies) were skipped (custom proxies are not supported)",
    ),
    (
        "mitm_modules",
        "MITM module(s) were skipped (MITM is not supported)",
    ),
];

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

/// Import profiles and settings from an existing FlClash installation.
///
/// Returns an empty report (all zeros/false, no warnings) when the store is
/// not on its first run or no FlClash data directory can be found. Failures to
/// read the FlClash database/settings are reported as warnings so that the
/// rest of the import can still proceed; only failures in our own temporary
/// directory or store writes are returned as errors.
pub fn import_from_flclash(paths: &Paths, store: &Store) -> Result<ImportReport> {
    import_from_flclash_with(paths, store, false)
}

/// Like [`import_from_flclash`], but `allow_existing` skips the first-run
/// guard. This is used for a root (sudo) data directory that may already hold
/// default settings from an earlier empty launch but no profiles yet: the
/// invoking user's FlClash data is then still imported into it.
pub fn import_from_flclash_with(
    paths: &Paths,
    store: &Store,
    allow_existing: bool,
) -> Result<ImportReport> {
    let mut report = ImportReport::default();
    if !allow_existing && !store.is_first_run()? {
        return Ok(report);
    }
    let Some(source_dir) = resolve_source_dir_from_env(paths) else {
        return Ok(report);
    };

    ensure_dirs(paths)?;
    let temp = TempDir::new()?;

    // ---- profiles ---------------------------------------------------------
    let mut profiles = import_profiles(&source_dir, paths, temp.path(), &mut report.warnings)?;
    profiles.sort_by_key(|profile| (profile.order, profile.id));

    // Only commit profile rows after all files have been copied, so a failure
    // while reading the database never leaves a half-imported profile list.
    for profile in &profiles {
        store.upsert_profile(profile)?;
    }
    report.profiles_imported = profiles.len();

    // ---- settings ---------------------------------------------------------
    let (settings, settings_imported) =
        import_settings(&source_dir, &profiles, &mut report.warnings)?;
    store.save_settings(&settings)?;
    report.settings_imported = settings_imported;

    // ---- geo data ---------------------------------------------------------
    report.geo_ready = paths.ensure_geo();

    Ok(report)
}

fn ensure_dirs(paths: &Paths) -> Result<()> {
    std::fs::create_dir_all(&paths.profiles_dir)?;
    std::fs::create_dir_all(&paths.home_dir)?;
    Ok(())
}

/// Pick the FlClash source directory: `FLCLASH_SOURCE_DIR` wins when set and
/// points to a directory, otherwise `paths.flclash_data_dir` when it is a
/// directory.
fn resolve_source_dir_from_env(paths: &Paths) -> Option<PathBuf> {
    let env_override = std::env::var_os(SOURCE_DIR_ENV).filter(|value| !value.is_empty());
    resolve_source_dir(env_override.as_deref(), paths.flclash_data_dir.as_deref())
}

/// Pure helper behind [`resolve_source_dir_from_env`].
fn resolve_source_dir(
    env_override: Option<&OsStr>,
    flclash_data_dir: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(env_value) = env_override {
        let candidate = PathBuf::from(env_value);
        return candidate.is_dir().then_some(candidate);
    }
    flclash_data_dir
        .map(Path::to_path_buf)
        .filter(|candidate| candidate.is_dir())
}

/// RAII temporary directory for the copied database.
struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new() -> Result<TempDir> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let base = std::env::temp_dir();
        for _ in 0..16 {
            let path = base.join(format!(
                "flclash-rs-import-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            match std::fs::create_dir(&path) {
                Ok(()) => return Ok(TempDir { path }),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(CoreError::Io(err)),
            }
        }
        Err(CoreError::Other(
            "could not create a temporary directory for the FlClash import".to_string(),
        ))
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

// ---------------------------------------------------------------------------
// Profiles
// ---------------------------------------------------------------------------

/// Copy the FlClash database into the temp dir, read `profiles`, and copy each
/// profile's YAML file. Database-level failures become warnings (empty result);
/// store/filesystem failures while writing our own data are returned.
fn import_profiles(
    source_dir: &Path,
    paths: &Paths,
    temp_dir: &Path,
    warnings: &mut Vec<String>,
) -> Result<Vec<Profile>> {
    let database = source_dir.join("database.sqlite");
    if !database.is_file() {
        warnings.push("FlClash database.sqlite not found; profiles were not imported".to_string());
        return Ok(Vec::new());
    }

    let Some(conn) = open_database_copy(source_dir, &database, temp_dir, warnings) else {
        return Ok(Vec::new());
    };

    inspect_unsupported_tables(&conn, warnings);

    let rows = match read_profile_rows(&conn) {
        Ok(rows) => rows,
        Err(err) => {
            warnings.push(format!("could not read FlClash profiles: {err}"));
            return Ok(Vec::new());
        }
    };
    drop(conn);

    let mut profiles = Vec::with_capacity(rows.len());
    for row in &rows {
        if let Some(profile) = map_profile(row, source_dir, paths, warnings) {
            profiles.push(profile);
        }
    }
    import_provider_caches(source_dir, paths, &profiles, warnings);
    Ok(profiles)
}

/// Copy `database.sqlite` (and `-wal`/`-shm` when present) into `temp_dir` and
/// open the copy. Returns `None` (with a warning) when the copy cannot be
/// opened.
fn open_database_copy(
    source_dir: &Path,
    database: &Path,
    temp_dir: &Path,
    warnings: &mut Vec<String>,
) -> Option<Connection> {
    let destination = temp_dir.join("database.sqlite");
    if let Err(err) = std::fs::copy(database, &destination) {
        warnings.push(format!("could not copy FlClash database: {err}"));
        return None;
    }
    for suffix in ["-wal", "-shm"] {
        let source = source_dir.join(format!("database.sqlite{suffix}"));
        if source.is_file() {
            let dest = temp_dir.join(format!("database.sqlite{suffix}"));
            if let Err(err) = std::fs::copy(&source, &dest) {
                warnings.push(format!("could not copy FlClash database{suffix}: {err}"));
            }
        }
    }
    // The copy is private to us, so open it read-write: that lets SQLite replay
    // the copied WAL without needing write access to the original files.
    match Connection::open(&destination) {
        Ok(conn) => {
            let _ = conn.busy_timeout(Duration::from_secs(5));
            Some(conn)
        }
        Err(err) => {
            warnings.push(format!("could not open FlClash database copy: {err}"));
            None
        }
    }
}

fn table_exists(conn: &Connection, table: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
        [table],
        |_| Ok(()),
    )
    .is_ok()
}

fn table_row_count(conn: &Connection, table: &str) -> Option<i64> {
    if !table_exists(conn, table) {
        return None;
    }
    // `table` is always one of our own constant identifiers.
    conn.query_row(&format!("SELECT COUNT(*) FROM \"{table}\""), [], |row| {
        row.get::<_, i64>(0)
    })
    .ok()
}

/// Warn about FlClash features stored in tables we do not import.
fn inspect_unsupported_tables(conn: &Connection, warnings: &mut Vec<String>) {
    let mut reported = 0usize;
    for (table, message) in UNSUPPORTED_TABLES {
        if let Some(count) = table_row_count(conn, table).filter(|count| *count > 0) {
            warnings.push(format!("{count} {message}"));
            reported += 1;
        }
    }
    for table in ["tailscale", "tailnets", "tailscale_settings"] {
        if let Some(count) = table_row_count(conn, table).filter(|count| *count > 0) {
            warnings.push(format!(
                "{count} Tailscale setting(s) were skipped (Tailscale is not supported)"
            ));
            reported += 1;
            break;
        }
    }
    let _ = reported;
}

/// A `profiles` row read by column name, tolerant of schema differences
/// between FlClash versions (missing columns simply read as `None`).
struct RawRow {
    columns: Vec<String>,
    values: Vec<SqlValue>,
}

impl RawRow {
    fn value(&self, name: &str) -> Option<&SqlValue> {
        let index = self
            .columns
            .iter()
            .position(|column| column.eq_ignore_ascii_case(name))?;
        self.values.get(index)
    }

    fn text(&self, name: &str) -> Option<String> {
        match self.value(name)? {
            SqlValue::Null => None,
            SqlValue::Text(text) => Some(text.clone()),
            SqlValue::Integer(number) => Some(number.to_string()),
            SqlValue::Real(number) => Some(number.to_string()),
            SqlValue::Blob(bytes) => std::str::from_utf8(bytes).ok().map(str::to_string),
        }
    }

    fn non_empty_text(&self, name: &str) -> Option<String> {
        self.text(name)
            .map(|text| text.trim().to_string())
            .filter(|text| !text.is_empty())
    }

    fn i64(&self, name: &str) -> Option<i64> {
        match self.value(name)? {
            SqlValue::Integer(number) => Some(*number),
            SqlValue::Real(number) => Some(*number as i64),
            SqlValue::Text(text) => {
                let trimmed = text.trim();
                trimmed
                    .parse::<i64>()
                    .ok()
                    .or_else(|| trimmed.parse::<f64>().ok().map(|number| number as i64))
            }
            _ => None,
        }
    }

    fn bool(&self, name: &str) -> Option<bool> {
        match self.value(name)? {
            SqlValue::Integer(number) => Some(*number != 0),
            SqlValue::Real(number) => Some(*number != 0.0),
            SqlValue::Text(text) => parse_bool(text),
            _ => None,
        }
    }
}

fn read_profile_rows(conn: &Connection) -> std::result::Result<Vec<RawRow>, rusqlite::Error> {
    if !table_exists(conn, "profiles") {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare("SELECT * FROM \"profiles\"")?;
    let columns: Vec<String> = stmt
        .column_names()
        .into_iter()
        .map(str::to_string)
        .collect();
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let mut values = Vec::with_capacity(columns.len());
        for index in 0..columns.len() {
            values.push(row.get::<_, SqlValue>(index)?);
        }
        out.push(RawRow {
            columns: columns.clone(),
            values,
        });
    }
    Ok(out)
}

/// Interpret a column that stores a JSON document; some FlClash/Drift versions
/// double-encode JSON strings.
fn parse_jsonish(text: &str) -> Option<Value> {
    let value: Value = serde_json::from_str(text).ok()?;
    match value {
        Value::String(inner) => match serde_json::from_str::<Value>(&inner) {
            Ok(parsed) => Some(parsed),
            Err(_) => Some(Value::String(inner)),
        },
        other => Some(other),
    }
}

fn is_empty_jsonish(text: &str) -> bool {
    let trimmed = text.trim();
    trimmed.is_empty() || matches!(trimmed, "{}" | "[]" | "null" | "~")
}

fn json_string_map(value: Option<Value>) -> Option<BTreeMap<String, String>> {
    let map = match value? {
        Value::Object(map) => map,
        _ => return None,
    };
    let mut out = BTreeMap::new();
    for (key, value) in map {
        match value {
            Value::String(text) => {
                out.insert(key, text);
            }
            Value::Null => {}
            other => {
                out.insert(key, other.to_string());
            }
        }
    }
    Some(out)
}

fn json_string_set(value: Option<Value>) -> Option<Vec<String>> {
    let array = match value? {
        Value::Array(array) => array,
        _ => return None,
    };
    Some(
        array
            .into_iter()
            .filter_map(|item| match item {
                Value::String(text) => Some(text),
                Value::Null => None,
                other => Some(other.to_string()),
            })
            .collect(),
    )
}

fn map_profile(
    row: &RawRow,
    source_dir: &Path,
    paths: &Paths,
    warnings: &mut Vec<String>,
) -> Option<Profile> {
    let Some(id) = row.i64("id") else {
        warnings.push("skipped a FlClash profile row without an id".to_string());
        return None;
    };
    let label = row
        .non_empty_text("label")
        .unwrap_or_else(|| format!("Profile {id}"));

    let kind = match row
        .text("type")
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "url" => ProfileType::Url,
        "file" => ProfileType::File,
        "custom" => ProfileType::Custom,
        other => {
            warnings.push(format!(
                "profile \"{label}\": unsupported FlClash type \"{other}\"; imported as custom"
            ));
            ProfileType::Custom
        }
    };

    let selected_map = match row.non_empty_text("selected_map") {
        None => BTreeMap::new(),
        Some(text) => match parse_jsonish(&text).and_then(|value| json_string_map(Some(value))) {
            Some(map) => map,
            None => {
                warnings.push(format!(
                    "profile \"{label}\": could not read saved selections (selected_map); skipped"
                ));
                BTreeMap::new()
            }
        },
    };

    let unfold_set = match row.non_empty_text("unfold_set") {
        None => Vec::new(),
        Some(text) => parse_jsonish(&text)
            .and_then(|value| json_string_set(Some(value)))
            .unwrap_or_default(),
    };

    let subscription_info = match row.non_empty_text("subscription_info") {
        None => None,
        Some(text) if text == "null" => None,
        Some(text) => {
            let parsed = parse_jsonish(&text)
                .and_then(|value| serde_json::from_value::<SubscriptionInfo>(value).ok());
            if parsed.is_none() {
                warnings.push(format!(
                    "profile \"{label}\": could not read subscription quota information; skipped"
                ));
            }
            parsed
        }
    };

    // ---- unsupported per-profile features ---------------------------------
    if let Some(script_id) = row.i64("script_id") {
        warnings.push(format!(
            "profile \"{label}\": FlClash script {script_id} is not supported and was skipped"
        ));
    }
    if let Some(extend_type) = row.non_empty_text("extend_type") {
        if !matches!(extend_type.as_str(), "standard" | "none") {
            warnings.push(format!(
                "profile \"{label}\": extend type \"{extend_type}\" is not supported and was ignored"
            ));
        }
    }
    if let Some(match_target) = row
        .non_empty_text("match_target")
        .filter(|text| !is_empty_jsonish(text))
    {
        let _ = match_target;
        warnings.push(format!(
            "profile \"{label}\": rule matching target is not supported and was skipped"
        ));
    }
    if let Some(exit_targets) = row
        .non_empty_text("exit_targets")
        .filter(|text| !is_empty_jsonish(text))
    {
        let _ = exit_targets;
        warnings.push(format!(
            "profile \"{label}\": per-rule exit targets are not supported and were skipped"
        ));
    }
    if let Some(overrides) = row
        .non_empty_text("overrides")
        .filter(|text| !is_empty_jsonish(text))
    {
        let _ = overrides;
        warnings.push(format!(
            "profile \"{label}\": profile overrides are not supported and were skipped"
        ));
    }

    // ---- profile YAML file ------------------------------------------------
    match copy_profile_file(source_dir, id, paths) {
        Ok(true) => {}
        Ok(false) => match kind {
            ProfileType::Url => warnings.push(format!(
                "profile \"{label}\": no local YAML file was found; refresh the subscription to download it"
            )),
            _ => {
                warnings.push(format!(
                    "profile \"{label}\": no local YAML file was found; profile was skipped"
                ));
                return None;
            }
        },
        Err(err) => match kind {
            ProfileType::Url => warnings.push(format!(
                "profile \"{label}\": could not copy its YAML file ({err}); refresh the subscription to download it"
            )),
            _ => {
                warnings.push(format!(
                    "profile \"{label}\": could not copy its YAML file ({err}); profile was skipped"
                ));
                return None;
            }
        },
    }

    let interval_ms = row
        .i64("auto_update_duration_millis")
        .filter(|value| *value > 0)
        .map(|value| value as u64)
        .unwrap_or(DEFAULT_UPDATE_INTERVAL_MS);

    Some(Profile {
        id,
        label,
        kind,
        url: row.text("url").unwrap_or_default().trim().to_string(),
        last_update: row.i64("last_update_date").unwrap_or(0),
        auto_update: row.bool("auto_update").unwrap_or(false),
        auto_update_interval_ms: interval_ms,
        selected_map,
        unfold_set,
        subscription_info,
        age_secret_key: row.non_empty_text("age_secret_key"),
        trust_inbounds: row.bool("trust_inbounds").unwrap_or(false),
        order: row.i64("order").unwrap_or(0),
    })
}

/// Copy `profiles/<id>.yaml` (or `.yml`) into our profiles directory.
///
/// Returns `Ok(true)` when copied, `Ok(false)` when the source file is absent,
/// and `Err(reason)` when reading/writing failed.
fn copy_profile_file(
    source_dir: &Path,
    id: i64,
    paths: &Paths,
) -> std::result::Result<bool, String> {
    let profiles_dir = source_dir.join("profiles");
    let source = [format!("{id}.yaml"), format!("{id}.yml")]
        .into_iter()
        .map(|name| profiles_dir.join(name))
        .find(|candidate| candidate.is_file());
    let Some(source) = source else {
        return Ok(false);
    };
    let bytes = std::fs::read(&source).map_err(|err| format!("{}: {err}", source.display()))?;
    let destination = paths.profile_file(id);
    crate::profile::atomic_write(&destination, &bytes)
        .map_err(|err| format!("{}: {err}", destination.display()))?;
    Ok(true)
}

// ---------------------------------------------------------------------------
// Rule / proxy provider caches
// ---------------------------------------------------------------------------

/// Copy FlClash's cached rule/proxy provider payloads into our core home so
/// imported profiles keep working offline on first launch.
///
/// FlClash confines providers at apply time to
/// `<profiles>/providers/<profile id>/<rules|proxies>/md5(name@url)` (legacy:
/// `md5(url)`) and rewrites the applied `path` to that absolute cache path.
/// The profile YAML on disk keeps its own relative paths (for example
/// `./ruleset/apple.yaml`), which our core resolves inside its own home. So
/// the profile is left untouched and the cached payloads are copied to the
/// matching location under [`Paths::home_dir`]. Existing files are never
/// overwritten, and missing caches (never downloaded by FlClash) are ignored.
fn import_provider_caches(
    source_dir: &Path,
    paths: &Paths,
    profiles: &[Profile],
    warnings: &mut Vec<String>,
) {
    for profile in profiles {
        let profile_path = paths.profile_file(profile.id);
        let Ok(bytes) = std::fs::read(&profile_path) else {
            continue;
        };
        let Ok(yaml) = serde_yaml::from_slice::<serde_yaml::Value>(&bytes) else {
            continue;
        };
        let Some(root) = yaml.as_mapping() else {
            continue;
        };
        for (section, kind_dir) in [("rule-providers", "rules"), ("proxy-providers", "proxies")] {
            let Some(providers) = root
                .get(serde_yaml::Value::String(section.to_string()))
                .and_then(|value| value.as_mapping())
            else {
                continue;
            };
            for (name, definition) in providers {
                let (Some(name), Some(definition)) = (name.as_str(), definition.as_mapping())
                else {
                    continue;
                };
                if definition.get("type").and_then(|value| value.as_str()) == Some("inline") {
                    continue;
                }
                let Some(relative) = definition
                    .get("path")
                    .and_then(|value| value.as_str())
                    .map(str::trim)
                    .filter(|path| !path.is_empty())
                else {
                    continue;
                };
                let Some(relative) = home_relative_provider_path(relative) else {
                    continue;
                };
                let url = definition
                    .get("url")
                    .and_then(|value| value.as_str())
                    .map(str::trim)
                    .filter(|url| !url.is_empty());
                // Current key is `name@url`; FlClash migrates older caches from
                // `md5(url)`. Without a URL the key is `<section>/<name>`.
                let mut candidates = Vec::new();
                if let Some(url) = url {
                    candidates.push(md5_hex(format!("{name}@{url}").as_bytes()));
                    candidates.push(md5_hex(url.as_bytes()));
                } else {
                    candidates.push(md5_hex(format!("{section}/{name}").as_bytes()));
                }
                let cache_dir = source_dir
                    .join("profiles")
                    .join("providers")
                    .join(profile.id.to_string())
                    .join(kind_dir);
                let Some(source) = candidates
                    .iter()
                    .map(|hash| cache_dir.join(hash))
                    .find(|candidate| candidate.is_file())
                else {
                    continue;
                };
                let destination = paths.home_dir.join(&relative);
                if destination.exists() {
                    continue;
                }
                if let Some(parent) = destination.parent() {
                    if let Err(err) = std::fs::create_dir_all(parent) {
                        warnings.push(format!(
                            "profile \"{}\": could not create provider cache directory: {err}",
                            profile.label
                        ));
                        continue;
                    }
                }
                if let Err(err) = std::fs::copy(&source, &destination) {
                    warnings.push(format!(
                        "profile \"{}\": could not copy cached provider \"{name}\": {err}",
                        profile.label
                    ));
                }
            }
        }
    }
}

/// Turn a provider `path` declared in a profile into a path relative to the
/// core home. Only plain relative paths are relocated; absolute paths and
/// paths that would escape the home (`..`) are left alone.
fn home_relative_provider_path(path: &str) -> Option<PathBuf> {
    let path = Path::new(path);
    if path.is_absolute() {
        return None;
    }
    let mut relative = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::Normal(part) => relative.push(part),
            std::path::Component::CurDir => {}
            _ => return None,
        }
    }
    (!relative.as_os_str().is_empty()).then_some(relative)
}

/// MD5 as lowercase hex — the hash FlClash uses for provider cache file names.
///
/// The workspace has no MD5 dependency and the algorithm is only needed for
/// this one legacy-compatible lookup, so it is implemented here (verified
/// against RFC 1321 vectors and a real FlClash cache name in the tests).
fn md5_hex(data: &[u8]) -> String {
    const SHIFTS: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];

    let mut message = data.to_vec();
    let bit_length = (data.len() as u64).wrapping_mul(8);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_length.to_le_bytes());

    let (mut a0, mut b0, mut c0, mut d0) = (
        0x67452301_u32,
        0xefcdab89_u32,
        0x98badcfe_u32,
        0x10325476_u32,
    );
    for chunk in message.chunks_exact(64) {
        let mut words = [0_u32; 16];
        for (index, word) in words.iter_mut().enumerate() {
            *word = u32::from_le_bytes([
                chunk[index * 4],
                chunk[index * 4 + 1],
                chunk[index * 4 + 2],
                chunk[index * 4 + 3],
            ]);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let next_b = b.wrapping_add(
                a.wrapping_add(f)
                    .wrapping_add(K[i])
                    .wrapping_add(words[g])
                    .rotate_left(SHIFTS[i]),
            );
            let old_d = d;
            d = c;
            c = b;
            b = next_b;
            a = old_d;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut digest = [0_u8; 16];
    digest[0..4].copy_from_slice(&a0.to_le_bytes());
    digest[4..8].copy_from_slice(&b0.to_le_bytes());
    digest[8..12].copy_from_slice(&c0.to_le_bytes());
    digest[12..16].copy_from_slice(&d0.to_le_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

/// Read `shared_preferences.json` and map it to [`AppSettings`].
///
/// Returns `(settings, imported)` where `imported` is `true` only when a
/// `flutter.config` document was actually parsed; default settings are still
/// returned (and saved by the caller) so the one-time import does not repeat
/// on the next launch. `current_profile_id` is validated against the imported
/// profiles.
fn import_settings(
    source_dir: &Path,
    profiles: &[Profile],
    warnings: &mut Vec<String>,
) -> Result<(AppSettings, bool)> {
    let prefs_path = source_dir.join("shared_preferences.json");
    let mut settings = AppSettings::default();
    let mut imported = false;
    if prefs_path.is_file() {
        match read_flutter_config(&prefs_path) {
            Ok(Some(config)) => {
                settings = settings_from_config(&config, warnings);
                imported = true;
            }
            Ok(None) => warnings.push(
                "FlClash shared_preferences.json has no flutter.config; default settings were used"
                    .to_string(),
            ),
            Err(err) => warnings.push(format!(
                "could not read FlClash settings ({err}); default settings were used"
            )),
        }
    } else {
        warnings.push(
            "FlClash shared_preferences.json not found; default settings were used".to_string(),
        );
    }

    // The previously selected profile may not exist in our store (e.g. its file
    // was missing and it was skipped, or the DB was unreadable).
    if let Some(current_id) = settings.current_profile_id {
        let exists = profiles.iter().any(|profile| profile.id == current_id);
        if !exists {
            let fallback = profiles.first().map(|profile| profile.id);
            settings.current_profile_id = fallback;
            match fallback {
                Some(fallback_id) => warnings.push(format!(
                    "FlClash current profile {current_id} was not imported; selected profile {fallback_id} instead"
                )),
                None => warnings.push(format!(
                    "FlClash current profile {current_id} was not imported"
                )),
            }
        }
    }

    Ok((settings, imported))
}

/// Read `flutter.config` from `shared_preferences.json`. Flutter stores it as
/// a JSON string; an already-decoded object is accepted as well.
fn read_flutter_config(path: &Path) -> Result<Option<Value>> {
    let text = std::fs::read_to_string(path)?;
    let prefs: Value = serde_json::from_str(&text)?;
    let Some(raw) = prefs.get("flutter.config") else {
        return Ok(None);
    };
    let config = match raw {
        Value::String(inner) => serde_json::from_str::<Value>(inner)?,
        Value::Object(_) => raw.clone(),
        _ => return Ok(None),
    };
    Ok(Some(config))
}

fn get<'a>(value: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut current = value;
    for key in path {
        current = current.get(*key)?;
    }
    Some(current)
}

fn parse_bool(text: &str) -> Option<bool> {
    match text.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" | "" => Some(false),
        _ => None,
    }
}

fn bool_at(value: &Value, path: &[&str]) -> Option<bool> {
    match get(value, path)? {
        Value::Bool(flag) => Some(*flag),
        Value::Number(number) => number
            .as_i64()
            .map(|number| number != 0)
            .or_else(|| number.as_f64().map(|number| number != 0.0)),
        Value::String(text) => parse_bool(text),
        _ => None,
    }
}

fn u64_at(value: &Value, path: &[&str]) -> Option<u64> {
    match get(value, path)? {
        Value::Number(number) => number
            .as_u64()
            .or_else(|| {
                number
                    .as_i64()
                    .filter(|number| *number >= 0)
                    .map(|number| number as u64)
            })
            .or_else(|| {
                number
                    .as_f64()
                    .filter(|number| number.is_finite() && *number >= 0.0)
                    .map(|number| number as u64)
            }),
        Value::String(text) => {
            let trimmed = text.trim();
            trimmed.parse::<u64>().ok().or_else(|| {
                trimmed
                    .parse::<f64>()
                    .ok()
                    .filter(|number| number.is_finite() && *number >= 0.0)
                    .map(|number| number as u64)
            })
        }
        _ => None,
    }
}

fn i64_at(value: &Value, path: &[&str]) -> Option<i64> {
    match get(value, path)? {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|n| n as i64)),
        Value::String(text) => text
            .trim()
            .parse::<i64>()
            .ok()
            .or_else(|| text.trim().parse::<f64>().ok().map(|n| n as i64)),
        _ => None,
    }
}

fn str_at<'a>(value: &'a Value, path: &[&str]) -> Option<&'a str> {
    get(value, path)?.as_str()
}

/// Parse a FlClash colour (ARGB int like `0xFFE56F53`, or a `#RRGGBB` /
/// `0xRRGGBB` string) into `0xRRGGBB`.
fn color_at(value: &Value, path: &[&str]) -> Option<u32> {
    let raw = match get(value, path)? {
        Value::Number(number) => number
            .as_u64()
            .or_else(|| number.as_i64().map(|number| number as u64))?,
        Value::String(text) => {
            let trimmed = text.trim();
            if let Some(hex) = trimmed
                .strip_prefix('#')
                .or_else(|| trimmed.strip_prefix("0x"))
                .or_else(|| trimmed.strip_prefix("0X"))
            {
                u64::from_str_radix(hex, 16).ok()?
            } else if (trimmed.len() == 6 || trimmed.len() == 8)
                && trimmed.chars().all(|ch| ch.is_ascii_hexdigit())
            {
                u64::from_str_radix(trimmed, 16).ok()?
            } else {
                trimmed.parse::<u64>().ok()?
            }
        }
        _ => return None,
    };
    Some((raw & 0xFF_FFFF) as u32)
}

fn settings_from_config(config: &Value, warnings: &mut Vec<String>) -> AppSettings {
    let mut settings = AppSettings::default();

    // ---- appSettingProps --------------------------------------------------
    if let Some(locale) = str_at(config, &["appSettingProps", "locale"]) {
        let lower = locale.trim().to_ascii_lowercase();
        if lower.starts_with("en") {
            settings.locale = Lang::En;
        } else if lower.starts_with("zh") {
            settings.locale = Lang::Zh;
        } else {
            warnings.push(format!(
                "unsupported FlClash locale \"{locale}\"; using the default locale"
            ));
        }
    }
    if let Some(flag) = bool_at(config, &["appSettingProps", "autoLaunch"]) {
        settings.auto_launch = flag;
    }
    if let Some(flag) = bool_at(config, &["appSettingProps", "silentLaunch"]) {
        settings.silent_launch = flag;
    }
    if let Some(flag) = bool_at(config, &["appSettingProps", "autoRun"]) {
        settings.auto_run = flag;
    }
    if let Some(flag) = bool_at(config, &["appSettingProps", "minimizeOnExit"]) {
        settings.minimize_on_exit = flag;
    }
    if let Some(flag) = bool_at(config, &["appSettingProps", "dashboardExitAddress"])
        .or_else(|| bool_at(config, &["appSettingProps", "statusCardExitAddress"]))
    {
        settings.dashboard_exit_address = flag;
    }
    if let Some(timeout) = u64_at(config, &["appSettingProps", "delayTestTimeout"]) {
        settings.delay_test_timeout_ms = timeout;
    }

    // ---- networkProps -----------------------------------------------------
    if let Some(flag) = bool_at(config, &["networkProps", "systemProxy"]) {
        settings.system_proxy = flag;
    }

    // ---- themeProps -------------------------------------------------------
    if let Some(color) = color_at(config, &["themeProps", "primaryColor"]) {
        settings.primary_color = color;
    }
    if let Some(mode) = str_at(config, &["themeProps", "themeMode"]) {
        settings.theme_mode = match mode.trim().to_ascii_lowercase().as_str() {
            "light" => ThemeMode::Light,
            "dark" => ThemeMode::Dark,
            "system" => ThemeMode::System,
            other => {
                warnings.push(format!(
                    "unsupported FlClash theme mode \"{other}\"; using system"
                ));
                ThemeMode::System
            }
        };
    }
    let color_style = str_at(config, &["themeProps", "colorStyle"])
        .map(str::to_string)
        .or_else(|| match str_at(config, &["themeProps", "schemeVariant"]) {
            Some("monochrome") => Some("monochrome".to_string()),
            Some("tonalSpot") | Some("neutral") => Some("soft".to_string()),
            _ => None,
        });
    if let Some(style) = color_style {
        settings.color_style = match style.trim().to_ascii_lowercase().as_str() {
            "vivid" => ColorStyle::Vivid,
            "tinted" => ColorStyle::Tinted,
            "soft" => ColorStyle::Soft,
            "monochrome" => ColorStyle::Monochrome,
            other => {
                warnings.push(format!(
                    "unsupported FlClash colour style \"{other}\"; using vivid"
                ));
                ColorStyle::Vivid
            }
        };
    }
    if let Some(flag) = bool_at(config, &["themeProps", "pureBlack"]) {
        settings.pure_black = flag;
    }
    if let Some(flag) = bool_at(config, &["themeProps", "filledPrefixIcons"]) {
        settings.filled_prefix_icons = flag;
    }

    // ---- proxiesStyleProps ------------------------------------------------
    if let Some(display) = str_at(config, &["proxiesStyleProps", "type"]) {
        settings.proxies_display = match display.trim().to_ascii_lowercase().as_str() {
            "grid" => ProxiesDisplay::Grid,
            // FlClash's "tab" and "list" both correspond to our list display.
            _ => ProxiesDisplay::List,
        };
    }
    if let Some(sort) = str_at(config, &["proxiesStyleProps", "sortType"]) {
        settings.proxies_sort = match sort.trim().to_ascii_lowercase().as_str() {
            "delay" => ProxiesSort::Delay,
            "name" => ProxiesSort::Name,
            _ => ProxiesSort::Default,
        };
    }
    if let Some(layout) = str_at(config, &["proxiesStyleProps", "layout"]) {
        settings.proxies_layout = match layout.trim().to_ascii_lowercase().as_str() {
            "loose" => ProxiesLayout::Loose,
            "tight" => ProxiesLayout::Tight,
            _ => ProxiesLayout::Standard,
        };
    }
    if let Some(flag) = bool_at(config, &["proxiesStyleProps", "hideTimeoutProxies"]) {
        settings.hide_timeout_proxies = flag;
    }

    // ---- patchClashConfig -------------------------------------------------
    let mixed_port = u64_at(config, &["patchClashConfig", "mixed-port"])
        .filter(|port| (1..=65535).contains(port))
        .or_else(|| {
            u64_at(config, &["patchClashConfig", "port"]).filter(|port| (1..=65535).contains(port))
        });
    match mixed_port {
        Some(port) => settings.mixed_port = port as u16,
        None => warnings.push(
            "FlClash mixed port was missing or invalid; using the default mixed port 7890"
                .to_string(),
        ),
    }

    if let Some(flag) = bool_at(config, &["patchClashConfig", "allow-lan"]) {
        settings.allow_lan = flag;
    }
    if let Some(address) = str_at(config, &["patchClashConfig", "bind-address"]) {
        let trimmed = address.trim();
        if !trimmed.is_empty() {
            settings.bind_address = trimmed.to_string();
        }
    }
    if let Some(flag) = bool_at(config, &["patchClashConfig", "ipv6"]) {
        settings.ipv6 = flag;
    }
    if let Some(mode) = str_at(config, &["patchClashConfig", "mode"]) {
        settings.mode = match mode.trim().to_ascii_lowercase().as_str() {
            "rule" => CoreMode::Rule,
            "global" => CoreMode::Global,
            "direct" => CoreMode::Direct,
            other => {
                warnings.push(format!(
                    "unsupported FlClash mode \"{other}\"; using rule mode"
                ));
                CoreMode::Rule
            }
        };
    }
    if let Some(level) = str_at(config, &["patchClashConfig", "log-level"]) {
        settings.log_level = match level.trim().to_ascii_lowercase().as_str() {
            "debug" => LogLevel::Debug,
            "info" => LogLevel::Info,
            "warning" | "warn" => LogLevel::Warning,
            "error" => LogLevel::Error,
            "silent" => LogLevel::Silent,
            other => {
                warnings.push(format!(
                    "unsupported FlClash log level \"{other}\"; using info"
                ));
                LogLevel::Info
            }
        };
    }
    if let Some(mode) = str_at(config, &["patchClashConfig", "find-process-mode"]) {
        settings.find_process_mode = match mode.trim().to_ascii_lowercase().as_str() {
            "always" => FindProcessMode::Always,
            "strict" => FindProcessMode::Strict,
            "off" => FindProcessMode::Off,
            other => {
                warnings.push(format!(
                    "unsupported FlClash find-process-mode \"{other}\"; using strict"
                ));
                FindProcessMode::Strict
            }
        };
    }
    if let Some(flag) = bool_at(config, &["patchClashConfig", "unified-delay"]) {
        settings.unified_delay = flag;
    }
    if let Some(flag) = bool_at(config, &["patchClashConfig", "tcp-concurrent"]) {
        settings.tcp_concurrent = flag;
    }
    if let Some(url) = str_at(config, &["patchClashConfig", "test-url"]) {
        let trimmed = url.trim();
        if !trimmed.is_empty() {
            settings.delay_test_url = trimmed.to_string();
        }
    }

    // TUN settings. `tun.enable` is imported as-is (the core requires
    // privileges for TUN; the engine reports a fault if it cannot start it).
    if let Some(flag) = bool_at(config, &["patchClashConfig", "tun", "enable"]) {
        settings.tun_enable = flag;
    }
    if let Some(stack) = str_at(config, &["patchClashConfig", "tun", "stack"]) {
        settings.tun_stack = match stack.trim().to_ascii_lowercase().as_str() {
            "system" => TunStack::System,
            "gvisor" => TunStack::Gvisor,
            "mixed" => TunStack::Mixed,
            other => {
                warnings.push(format!(
                    "unsupported FlClash TUN stack \"{other}\"; using mixed"
                ));
                TunStack::Mixed
            }
        };
    }
    if let Some(flag) = bool_at(config, &["patchClashConfig", "tun", "auto-route"]) {
        settings.tun_auto_route = flag;
    }
    if let Some(flag) = bool_at(
        config,
        &["patchClashConfig", "tun", "auto-detect-interface"],
    ) {
        settings.tun_auto_detect_interface = flag;
    }
    if let Some(flag) = bool_at(
        config,
        &["patchClashConfig", "tun-override", "strict-route"],
    )
    .or_else(|| bool_at(config, &["patchClashConfig", "tun", "strict-route"]))
    {
        settings.tun_strict_route = flag;
    }
    if let Some(hijack) = get(config, &["patchClashConfig", "tun-override", "dns-hijack"])
        .or_else(|| get(config, &["patchClashConfig", "tun", "dns-hijack"]))
    {
        settings.tun_dns_hijack = match hijack {
            Value::Array(items) => !items.is_empty(),
            Value::String(text) => !text.trim().is_empty(),
            Value::Bool(flag) => *flag,
            _ => settings.tun_dns_hijack,
        };
    }
    if let Some(mtu) = u64_at(config, &["patchClashConfig", "tun", "mtu"])
        .or_else(|| u64_at(config, &["patchClashConfig", "tun-override", "mtu"]))
        .filter(|mtu| (1..=u32::MAX as u64).contains(mtu))
    {
        settings.tun_mtu = mtu as u32;
    }

    // DNS override: FlClash overrides the profile's DNS when its own DNS
    // section is enabled or when specific `dns-override-keys` were selected.
    let dns_enabled = bool_at(config, &["patchClashConfig", "dns", "enable"]).unwrap_or(false);
    let dns_keys_nonempty = get(config, &["patchClashConfig", "dns-override-keys"])
        .map(|value| match value {
            Value::Array(items) => !items.is_empty(),
            Value::Object(map) => !map.is_empty(),
            Value::String(text) => !text.trim().is_empty(),
            _ => false,
        })
        .unwrap_or(false);
    settings.dns_override = dns_enabled || dns_keys_nonempty;

    // ---- unsupported feature warnings -------------------------------------
    if bool_at(config, &["patchClashConfig", "mitm", "enable"]) == Some(true) {
        warnings.push("FlClash MITM settings are not supported and were skipped".to_string());
    }
    if bool_at(config, &["patchClashConfig", "tailscale", "enable"]) == Some(true) {
        warnings.push("FlClash Tailscale settings are not supported and were skipped".to_string());
    }

    // ---- current profile --------------------------------------------------
    if let Some(current) = i64_at(config, &["currentProfileId"]) {
        settings.current_profile_id = Some(current);
    }

    settings
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    fn unique_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "flclash-rs-import-test-{tag}-{}-{}",
            std::process::id(),
            TEST_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    struct TestDirs {
        data_dir: PathBuf,
        source_dir: PathBuf,
    }

    impl Drop for TestDirs {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.data_dir);
            let _ = std::fs::remove_dir_all(&self.source_dir);
        }
    }

    fn test_dirs(tag: &str) -> TestDirs {
        let data_dir = unique_dir(&format!("{tag}-data"));
        let source_dir = unique_dir(&format!("{tag}-source"));
        TestDirs {
            data_dir,
            source_dir,
        }
    }

    fn test_paths(data_dir: &Path, source_dir: &Path) -> Paths {
        let mut paths = Paths::discover().with_data_dir(data_dir);
        paths.flclash_data_dir = Some(source_dir.to_path_buf());
        paths
    }

    /// A minimal FlClash-like database with the real `profiles` schema (the
    /// columns that matter; a couple of extra tables stand in for unsupported
    /// features).
    fn create_flclash_db(source_dir: &Path, rows: &[TestProfile]) {
        let db = source_dir.join("database.sqlite");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE "profiles" (
                "id" INTEGER NOT NULL,
                "type" TEXT NOT NULL,
                "label" TEXT NOT NULL,
                "current_group_name" TEXT NULL,
                "url" TEXT NOT NULL,
                "age_secret_key" TEXT NULL,
                "last_update_date" INTEGER NULL,
                "extend_type" TEXT NOT NULL,
                "script_id" INTEGER NULL,
                "match_target" TEXT NULL,
                "exit_targets" TEXT NULL,
                "auto_update_duration_millis" INTEGER NOT NULL,
                "subscription_info" TEXT NULL,
                "auto_update" INTEGER NOT NULL,
                "trust_inbounds" INTEGER NOT NULL DEFAULT 0,
                "selected_map" TEXT NOT NULL,
                "unfold_set" TEXT NOT NULL,
                "order" INTEGER NULL,
                "overrides" TEXT NULL,
                PRIMARY KEY ("id")
            );
            CREATE TABLE "scripts" ("id" INTEGER NOT NULL, "label" TEXT NOT NULL, PRIMARY KEY ("id"));
            CREATE TABLE "rules" ("id" INTEGER NOT NULL, "profile_id" INTEGER NOT NULL, PRIMARY KEY ("id"));
            CREATE TABLE "proxy_groups" ("id" INTEGER NOT NULL, "profile_id" INTEGER NOT NULL, PRIMARY KEY ("id"));
            "#,
        )
        .unwrap();
        for profile in rows {
            conn.execute(
                r#"INSERT INTO profiles
                    (id, type, label, url, age_secret_key, last_update_date, extend_type,
                     script_id, match_target, exit_targets, auto_update_duration_millis,
                     subscription_info, auto_update, trust_inbounds, selected_map,
                     unfold_set, "order", overrides)
                   VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)"#,
                rusqlite::params![
                    profile.id,
                    profile.kind,
                    profile.label,
                    profile.url,
                    profile.age_secret_key,
                    profile.last_update_date,
                    profile.extend_type,
                    profile.script_id,
                    profile.match_target,
                    profile.exit_targets,
                    profile.auto_update_duration_millis,
                    profile.subscription_info,
                    profile.auto_update,
                    profile.trust_inbounds,
                    profile.selected_map,
                    profile.unfold_set,
                    profile.order,
                    profile.overrides,
                ],
            )
            .unwrap();
        }
        // Unsupported feature rows so warnings are exercised.
        conn.execute("INSERT INTO scripts (id, label) VALUES (1, 'script')", [])
            .unwrap();
        conn.execute("INSERT INTO rules (id, profile_id) VALUES (1, 1)", [])
            .unwrap();
        conn.execute("INSERT INTO rules (id, profile_id) VALUES (2, 1)", [])
            .unwrap();
    }

    struct TestProfile {
        id: i64,
        kind: &'static str,
        label: &'static str,
        url: &'static str,
        age_secret_key: Option<&'static str>,
        last_update_date: Option<i64>,
        extend_type: &'static str,
        script_id: Option<i64>,
        match_target: Option<&'static str>,
        exit_targets: Option<&'static str>,
        auto_update_duration_millis: i64,
        subscription_info: Option<&'static str>,
        auto_update: i64,
        trust_inbounds: i64,
        selected_map: &'static str,
        unfold_set: &'static str,
        order: Option<i64>,
        overrides: Option<&'static str>,
    }

    impl TestProfile {
        fn url(id: i64, label: &'static str, url: &'static str, order: Option<i64>) -> TestProfile {
            TestProfile {
                id,
                kind: "url",
                label,
                url,
                age_secret_key: None,
                last_update_date: Some(1_797_441_757),
                extend_type: "standard",
                script_id: None,
                match_target: None,
                exit_targets: Some("{}"),
                auto_update_duration_millis: 86_400_000,
                subscription_info: None,
                auto_update: 1,
                trust_inbounds: 0,
                selected_map: "{}",
                unfold_set: "[]",
                order,
                overrides: None,
            }
        }
    }

    const URL_ID: i64 = 391_641_275_637_436_416;
    const URL_YAML: &str = "proxies:\n  - name: hk1\n    type: ss\n    server: 1.2.3.4\n    port: 443\n    cipher: aes-128-gcm\n    password: pw\n";
    const CUSTOM_YAML: &str =
        "proxies:\n  - name: local1\n    type: socks5\n    server: 127.0.0.1\n    port: 1080\n";
    const OVERRIDES_YAML: &str = "proxies: []\n";

    fn write_profile_file(source_dir: &Path, id: i64, content: &str) {
        let dir = source_dir.join("profiles");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{id}.yaml")), content).unwrap();
    }

    /// Build a realistic FlClash-shaped prefs document matching the real
    /// installation's settings.
    fn real_style_flutter_config(current_profile: i64) -> Value {
        serde_json::json!({
            "currentProfileId": current_profile,
            "appSettingProps": {
                "locale": "zh",
                "autoLaunch": true,
                "silentLaunch": true,
                "autoRun": true,
                "minimizeOnExit": true,
                "statusCardExitAddress": true,
                "delayTestTimeout": 8000,
                "userAgents": ["clash-verge/v2.4.2", "ClashforWindows/0.19.23"]
            },
            "networkProps": { "systemProxy": false, "pacMode": false },
            "vpnProps": { "enable": true, "systemProxy": true, "ipv6": false },
            "themeProps": {
                "primaryColor": 4293938451u64,
                "themeMode": "system",
                "colorStyle": "vivid",
                "pureBlack": true,
                "filledPrefixIcons": false
            },
            "proxiesStyleProps": {
                "type": "list",
                "sortType": "none",
                "layout": "standard",
                "hideTimeoutProxies": false
            },
            "patchClashConfig": {
                "mixed-port": 7890,
                "port": 0,
                "socks-port": 0,
                "redir-port": 0,
                "tproxy-port": 0,
                "allow-lan": false,
                "bind-address": "*",
                "mode": "rule",
                "log-level": "error",
                "ipv6": false,
                "find-process-mode": "strict",
                "unified-delay": true,
                "tcp-concurrent": true,
                "test-url": "https://www.gstatic.com/generate_204",
                "tun": {
                    "enable": true,
                    "device": "FlClash",
                    "route-address": [],
                    "mtu": 9000,
                    "congestion-controller": "cubic",
                    "route-exclude-address": []
                },
                "tun-override": {
                    "mtu": 9000,
                    "congestion-controller": "cubic",
                    "strict-route": false,
                    "dns-hijack": ["any:53"],
                    "route-address": [],
                    "route-exclude-address": []
                },
                "dns": { "enable": false, "listen": "", "enhanced-mode": "redir-host" },
                "dns-override-keys": [],
                "mitm": { "enable": false }
            }
        })
    }

    fn write_prefs(source_dir: &Path, config: &Value) {
        let prefs = serde_json::json!({
            "flutter.config": serde_json::to_string(config).unwrap(),
            "flutter.version": "3.32.0",
        });
        std::fs::write(
            source_dir.join("shared_preferences.json"),
            serde_json::to_vec(&prefs).unwrap(),
        )
        .unwrap();
    }

    fn build_synthetic_source(source_dir: &Path, current_profile: i64) {
        write_profile_file(source_dir, URL_ID, URL_YAML);
        write_profile_file(source_dir, 42, CUSTOM_YAML);
        write_profile_file(source_dir, 45, OVERRIDES_YAML);
        // Profile 43 (file) intentionally has no YAML file → skipped.
        // Profile 44 (url) intentionally has no YAML file → kept, warned.

        let mut url_profile = TestProfile::url(
            URL_ID,
            "SharkCloud",
            "https://example.com/sub?token=abc",
            None,
        );
        url_profile.subscription_info = Some(
            r#"{"upload":511412357,"download":93503122964,"total":107374182400,"expire":1804227787}"#,
        );
        url_profile.selected_map = r#"{"自动选择":"anytls 香港 1"}"#;
        url_profile.unfold_set = r#"["自动选择"]"#;

        let custom = TestProfile {
            id: 42,
            kind: "custom",
            label: "My Custom",
            url: "",
            age_secret_key: Some("AGE-SECRET-KEY"),
            last_update_date: Some(1_700_000_000),
            extend_type: "standard",
            script_id: None,
            match_target: None,
            exit_targets: Some("{}"),
            auto_update_duration_millis: 3_600_000,
            subscription_info: None,
            auto_update: 0,
            trust_inbounds: 1,
            selected_map: r#"{"G":"x"}"#,
            unfold_set: r#"["G"]"#,
            order: Some(1),
            overrides: None,
        };

        let file_missing = TestProfile {
            id: 43,
            kind: "file",
            label: "Missing File",
            url: "",
            age_secret_key: None,
            last_update_date: None,
            extend_type: "standard",
            script_id: None,
            match_target: None,
            exit_targets: Some("{}"),
            auto_update_duration_millis: 86_400_000,
            subscription_info: None,
            auto_update: 0,
            trust_inbounds: 0,
            selected_map: "{}",
            unfold_set: "[]",
            order: Some(2),
            overrides: None,
        };

        let url_missing =
            TestProfile::url(44, "Remote Only", "https://example.com/remote", Some(3));

        let mut with_overrides =
            TestProfile::url(45, "With Extras", "https://example.com/extras", Some(4));
        with_overrides.extend_type = "script";
        with_overrides.script_id = Some(7);
        with_overrides.match_target = Some("SomeRule");
        with_overrides.exit_targets = Some(r#"{"a":"b"}"#);
        with_overrides.overrides = Some(r#"{"dns":{"enable":true}}"#);

        create_flclash_db(
            source_dir,
            &[
                url_profile,
                custom,
                file_missing,
                url_missing,
                with_overrides,
            ],
        );
        write_prefs(source_dir, &real_style_flutter_config(current_profile));
    }

    fn open_store(paths: &Paths) -> Store {
        Store::open(&paths.database_path).unwrap()
    }

    // ---- no-op paths ------------------------------------------------------

    #[test]
    fn resolve_source_dir_prefers_env_and_requires_a_directory() {
        let dirs = test_dirs("resolve");
        // Env override pointing at a directory wins.
        let env = dirs.source_dir.as_os_str();
        assert_eq!(
            resolve_source_dir(Some(env), Some(Path::new("/definitely/not/here"))),
            Some(dirs.source_dir.clone())
        );
        // Env override pointing at a non-directory is not replaced by the
        // fallback: an explicit override means "use this or nothing".
        assert_eq!(
            resolve_source_dir(
                Some(OsStr::new("/definitely/not/here")),
                Some(&dirs.source_dir)
            ),
            None
        );
        // No env override: use the discovered data dir if it exists.
        assert_eq!(
            resolve_source_dir(None, Some(&dirs.source_dir)),
            Some(dirs.source_dir.clone())
        );
        assert_eq!(
            resolve_source_dir(None, Some(Path::new("/definitely/not/here"))),
            None
        );
        assert_eq!(resolve_source_dir(None, None), None);
    }

    #[test]
    fn import_is_noop_when_store_is_not_first_run() {
        let dirs = test_dirs("noop-store");
        let paths = test_paths(&dirs.data_dir, &dirs.source_dir);
        build_synthetic_source(&dirs.source_dir, URL_ID);
        let store = open_store(&paths);
        // Mark the store as already used: one profile is enough.
        store.save_settings(&AppSettings::default()).unwrap();

        let report = import_from_flclash(&paths, &store).unwrap();
        assert_eq!(report.profiles_imported, 0);
        assert!(!report.settings_imported);
        assert!(!report.geo_ready);
        assert!(
            report.warnings.is_empty(),
            "warnings: {:?}",
            report.warnings
        );
        assert!(store.list_profiles().unwrap().is_empty());
    }

    #[test]
    fn import_skips_first_run_guard_when_allowed_for_sudo_data_dir() {
        let dirs = test_dirs("sudo-existing");
        let paths = test_paths(&dirs.data_dir, &dirs.source_dir);
        build_synthetic_source(&dirs.source_dir, URL_ID);
        let store = open_store(&paths);
        // An earlier empty sudo launch stored default settings only.
        store.save_settings(&AppSettings::default()).unwrap();
        assert!(!store.is_first_run().unwrap());

        let report = import_from_flclash_with(&paths, &store, true).unwrap();
        assert_eq!(
            report.profiles_imported, 4,
            "warnings: {:?}",
            report.warnings
        );
        assert!(report.settings_imported);
        assert!(!store.list_profiles().unwrap().is_empty());

        // Without the flag the same store stays a no-op.
        let again = import_from_flclash(&paths, &store).unwrap();
        assert_eq!(again.profiles_imported, 0);
    }

    #[test]
    fn import_is_noop_when_source_dir_is_missing() {
        let dirs = test_dirs("noop-source");
        let missing = dirs.source_dir.join("does-not-exist");
        let paths = test_paths(&dirs.data_dir, &missing);
        let store = open_store(&paths);
        let report = import_from_flclash(&paths, &store).unwrap();
        assert_eq!(report.profiles_imported, 0);
        assert!(!report.settings_imported);
        assert!(!report.geo_ready);
        assert!(report.warnings.is_empty());
        assert!(store.is_first_run().unwrap());
    }

    // ---- full import ------------------------------------------------------

    #[test]
    fn imports_real_style_flclash_installation() {
        let dirs = test_dirs("full");
        let paths = test_paths(&dirs.data_dir, &dirs.source_dir);
        build_synthetic_source(&dirs.source_dir, URL_ID);
        let store = open_store(&paths);

        let report = import_from_flclash(&paths, &store).unwrap();

        // Profiles 43 (missing file, file kind) was skipped; URL_ID, 42, 44
        // and 45 were imported.
        assert_eq!(
            report.profiles_imported, 4,
            "warnings: {:?}",
            report.warnings
        );
        assert!(report.settings_imported);
        assert!(!store.is_first_run().unwrap());

        // Warnings: scripts + rules from the DB, missing-file skip, URL
        // without file, and extras on profile 45.
        let joined = report.warnings.join("\n");
        assert!(joined.contains("script"), "warnings: {joined}");
        assert!(joined.contains("custom rule"), "warnings: {joined}");
        assert!(joined.contains("Missing File"), "warnings: {joined}");
        assert!(joined.contains("Remote Only"), "warnings: {joined}");
        assert!(joined.contains("With Extras"), "warnings: {joined}");

        // Ordered by (order, id): URL_ID (order null → 0), 42 (1), 44 (3), 45 (4).
        let profiles = store.list_profiles().unwrap();
        let ids: Vec<i64> = profiles.iter().map(|profile| profile.id).collect();
        assert_eq!(ids, vec![URL_ID, 42, 44, 45]);

        // ---- URL profile ----
        let url = &profiles[0];
        assert_eq!(url.label, "SharkCloud");
        assert_eq!(url.kind, ProfileType::Url);
        assert_eq!(url.url, "https://example.com/sub?token=abc");
        assert_eq!(url.last_update, 1_797_441_757);
        assert!(url.auto_update);
        assert_eq!(url.auto_update_interval_ms, 86_400_000);
        assert!(!url.trust_inbounds);
        assert_eq!(url.age_secret_key, None);
        let info = url.subscription_info.as_ref().unwrap();
        assert_eq!(info.upload, 511_412_357);
        assert_eq!(info.download, 93_503_122_964);
        assert_eq!(info.total, 107_374_182_400);
        assert_eq!(info.expire, 1_804_227_787);
        assert_eq!(
            url.selected_map.get("自动选择").map(String::as_str),
            Some("anytls 香港 1")
        );
        assert_eq!(url.unfold_set, vec!["自动选择".to_string()]);
        assert_eq!(
            std::fs::read_to_string(paths.profile_file(URL_ID)).unwrap(),
            URL_YAML
        );

        // ---- custom profile ----
        let custom = &profiles[1];
        assert_eq!(custom.label, "My Custom");
        assert_eq!(custom.kind, ProfileType::Custom);
        assert_eq!(custom.last_update, 1_700_000_000);
        assert!(!custom.auto_update);
        assert_eq!(custom.auto_update_interval_ms, 3_600_000);
        assert!(custom.trust_inbounds);
        assert_eq!(custom.age_secret_key.as_deref(), Some("AGE-SECRET-KEY"));
        assert_eq!(custom.selected_map.get("G").map(String::as_str), Some("x"));
        assert_eq!(custom.unfold_set, vec!["G".to_string()]);
        assert_eq!(custom.subscription_info, None);
        assert_eq!(
            std::fs::read_to_string(paths.profile_file(42)).unwrap(),
            CUSTOM_YAML
        );

        // ---- URL profile without a local file: kept so it can be refreshed ----
        let remote = &profiles[2];
        assert_eq!(remote.kind, ProfileType::Url);
        assert_eq!(remote.url, "https://example.com/remote");
        assert!(!paths.profile_file(44).exists());

        // ---- profile with unsupported extras: imported, extras dropped ----
        let extras = &profiles[3];
        assert_eq!(extras.label, "With Extras");
        assert_eq!(
            std::fs::read_to_string(paths.profile_file(45)).unwrap(),
            OVERRIDES_YAML
        );

        // Skipped file profile left no YAML file and no DB row.
        assert!(!paths.profile_file(43).exists());
        assert!(store.get_profile(43).unwrap().is_none());

        // ---- settings ----
        let settings = store.load_settings().unwrap();
        assert_eq!(settings.locale, Lang::Zh);
        assert!(settings.auto_launch);
        assert!(settings.silent_launch);
        assert!(settings.auto_run);
        assert!(settings.minimize_on_exit);
        assert!(!settings.system_proxy);
        assert!(settings.dashboard_exit_address);
        assert_eq!(settings.delay_test_timeout_ms, 8000);
        assert_eq!(
            settings.primary_color,
            (4_293_938_451u64 & 0xFF_FFFF) as u32
        );
        assert_eq!(settings.theme_mode, ThemeMode::System);
        assert_eq!(settings.color_style, ColorStyle::Vivid);
        assert!(settings.pure_black);
        assert!(!settings.filled_prefix_icons);
        assert_eq!(settings.proxies_display, ProxiesDisplay::List);
        assert_eq!(settings.proxies_sort, ProxiesSort::Default);
        assert_eq!(settings.proxies_layout, ProxiesLayout::Standard);
        assert!(!settings.hide_timeout_proxies);
        assert_eq!(settings.mixed_port, 7890);
        assert!(!settings.allow_lan);
        assert_eq!(settings.bind_address, "*");
        assert!(!settings.ipv6);
        assert_eq!(settings.mode, CoreMode::Rule);
        assert_eq!(settings.log_level, LogLevel::Error);
        assert_eq!(settings.find_process_mode, FindProcessMode::Strict);
        assert!(settings.unified_delay);
        assert!(settings.tcp_concurrent);
        assert_eq!(
            settings.delay_test_url,
            "https://www.gstatic.com/generate_204"
        );
        assert!(settings.tun_enable);
        assert_eq!(settings.tun_stack, TunStack::Mixed);
        assert!(settings.tun_auto_route);
        assert!(settings.tun_auto_detect_interface);
        assert!(!settings.tun_strict_route);
        assert!(settings.tun_dns_hijack);
        assert_eq!(settings.tun_mtu, 9000);
        assert!(!settings.dns_override);
        assert_eq!(settings.current_profile_id, Some(URL_ID));

        // ---- the FlClash source directory was not modified ----
        assert!(!dirs.source_dir.join("flclash.sqlite").exists());
        assert_eq!(
            std::fs::read_to_string(
                dirs.source_dir
                    .join("profiles")
                    .join(format!("{URL_ID}.yaml"))
            )
            .unwrap(),
            URL_YAML
        );
        let prefs: Value = serde_json::from_slice(
            &std::fs::read(dirs.source_dir.join("shared_preferences.json")).unwrap(),
        )
        .unwrap();
        assert!(prefs.get("flutter.config").is_some());

        // A second import is a no-op now that the store is initialized.
        let second = import_from_flclash(&paths, &store).unwrap();
        assert_eq!(second.profiles_imported, 0);
        assert!(!second.settings_imported);
        assert_eq!(store.list_profiles().unwrap().len(), 4);
    }

    #[test]
    fn import_maps_alternative_prefs_variants() {
        let dirs = test_dirs("variants");
        let paths = test_paths(&dirs.data_dir, &dirs.source_dir);
        write_profile_file(&dirs.source_dir, 7, "proxies: []\n");
        let profile = TestProfile {
            id: 7,
            kind: "url",
            label: "Alt",
            url: "https://example.com/alt",
            age_secret_key: None,
            last_update_date: Some(123),
            extend_type: "standard",
            script_id: None,
            match_target: None,
            exit_targets: Some("{}"),
            auto_update_duration_millis: 86_400_000,
            subscription_info: None,
            auto_update: 1,
            trust_inbounds: 0,
            selected_map: "{}",
            unfold_set: "[]",
            order: None,
            overrides: None,
        };
        create_flclash_db(&dirs.source_dir, &[profile]);

        // Older/alternate shape: English locale, light theme, tinted colours,
        // grid display, delay sorting, loose layout, global mode, warning log
        // level, "off" process mode, TUN off, profile DNS override, system
        // proxy on, and the current profile pointing at a non-imported id.
        let config = serde_json::json!({
            "currentProfileId": 999,
            "appSettingProps": {
                "locale": "en_US",
                "autoLaunch": false,
                "silentLaunch": false,
                "autoRun": false,
                "minimizeOnExit": false,
                "dashboardExitAddress": false,
                "delayTestTimeout": 0
            },
            "networkProps": { "systemProxy": true },
            "themeProps": {
                "primaryColor": "#336699",
                "themeMode": "light",
                "colorStyle": "tinted",
                "pureBlack": false,
                "filledPrefixIcons": true
            },
            "proxiesStyleProps": {
                "type": "grid",
                "sortType": "delay",
                "layout": "loose",
                "hideTimeoutProxies": true
            },
            "patchClashConfig": {
                "mixed-port": 0,
                "port": 17890,
                "allow-lan": true,
                "bind-address": "0.0.0.0",
                "mode": "global",
                "log-level": "debug",
                "ipv6": true,
                "find-process-mode": "off",
                "unified-delay": false,
                "tcp-concurrent": false,
                "tun": { "enable": false, "stack": "gvisor", "auto-route": false, "auto-detect-interface": false, "mtu": 1400 },
                "tun-override": { "strict-route": true, "dns-hijack": [] },
                "dns": { "enable": true, "listen": "127.0.0.1:1053" },
                "dns-override-keys": [],
                "mitm": { "enable": true },
                "tailscale": { "enable": true }
            }
        });
        write_prefs(&dirs.source_dir, &config);
        let store = open_store(&paths);

        let report = import_from_flclash(&paths, &store).unwrap();
        assert_eq!(
            report.profiles_imported, 1,
            "warnings: {:?}",
            report.warnings
        );
        assert!(report.settings_imported);

        let settings = store.load_settings().unwrap();
        assert_eq!(settings.locale, Lang::En);
        assert!(!settings.auto_launch);
        assert!(!settings.silent_launch);
        assert!(!settings.auto_run);
        assert!(!settings.minimize_on_exit);
        assert!(!settings.dashboard_exit_address);
        assert_eq!(settings.delay_test_timeout_ms, 0);
        assert!(settings.system_proxy);
        assert_eq!(settings.primary_color, 0x33_66_99);
        assert_eq!(settings.theme_mode, ThemeMode::Light);
        assert_eq!(settings.color_style, ColorStyle::Tinted);
        assert!(settings.filled_prefix_icons);
        assert_eq!(settings.proxies_display, ProxiesDisplay::Grid);
        assert_eq!(settings.proxies_sort, ProxiesSort::Delay);
        assert_eq!(settings.proxies_layout, ProxiesLayout::Loose);
        assert!(settings.hide_timeout_proxies);
        // mixed-port 0 falls back to the legacy `port` field.
        assert_eq!(settings.mixed_port, 17890);
        assert!(settings.allow_lan);
        assert_eq!(settings.bind_address, "0.0.0.0");
        assert!(settings.ipv6);
        assert_eq!(settings.mode, CoreMode::Global);
        assert_eq!(settings.log_level, LogLevel::Debug);
        assert_eq!(settings.find_process_mode, FindProcessMode::Off);
        assert!(!settings.unified_delay);
        assert!(!settings.tcp_concurrent);
        assert!(!settings.tun_enable);
        assert_eq!(settings.tun_stack, TunStack::Gvisor);
        assert!(!settings.tun_auto_route);
        assert!(!settings.tun_auto_detect_interface);
        assert!(settings.tun_strict_route);
        assert!(!settings.tun_dns_hijack);
        assert_eq!(settings.tun_mtu, 1400);
        assert!(settings.dns_override);
        // Current profile 999 does not exist → first imported profile.
        assert_eq!(settings.current_profile_id, Some(7));

        let joined = report.warnings.join("\n");
        assert!(joined.contains("current profile 999"), "warnings: {joined}");
        assert!(joined.contains("MITM"), "warnings: {joined}");
        assert!(joined.contains("Tailscale"), "warnings: {joined}");
    }

    #[test]
    fn import_tolerates_missing_prefs_and_database() {
        // -- missing prefs, DB present --
        let dirs = test_dirs("db-only");
        let paths = test_paths(&dirs.data_dir, &dirs.source_dir);
        write_profile_file(&dirs.source_dir, 11, "proxies: []\n");
        let profile = TestProfile {
            id: 11,
            kind: "file",
            label: "Local",
            url: "",
            age_secret_key: None,
            last_update_date: None,
            extend_type: "standard",
            script_id: None,
            match_target: None,
            exit_targets: None,
            auto_update_duration_millis: 0, // invalid/absent → default interval
            subscription_info: None,
            auto_update: 0,
            trust_inbounds: 0,
            selected_map: "{}",
            unfold_set: "[]",
            order: None,
            overrides: None,
        };
        create_flclash_db(&dirs.source_dir, &[profile]);
        let store = open_store(&paths);

        let report = import_from_flclash(&paths, &store).unwrap();
        assert_eq!(report.profiles_imported, 1);
        assert!(!report.settings_imported);
        assert!(report
            .warnings
            .iter()
            .any(|warning| warning.contains("shared_preferences.json")));
        // Default settings are saved so the one-time import does not repeat.
        let settings = store.load_settings().unwrap();
        assert_eq!(settings, AppSettings::default());
        let imported = store.get_profile(11).unwrap().unwrap();
        assert_eq!(imported.auto_update_interval_ms, DEFAULT_UPDATE_INTERVAL_MS);
        assert!(!store.is_first_run().unwrap());

        // -- missing database, prefs present --
        let dirs = test_dirs("prefs-only");
        let paths = test_paths(&dirs.data_dir, &dirs.source_dir);
        write_prefs(&dirs.source_dir, &real_style_flutter_config(URL_ID));
        let store = open_store(&paths);
        let report = import_from_flclash(&paths, &store).unwrap();
        assert_eq!(report.profiles_imported, 0);
        assert!(report.settings_imported);
        assert!(report
            .warnings
            .iter()
            .any(|warning| warning.contains("database.sqlite")));
        let settings = store.load_settings().unwrap();
        // currentProfileId had no imported profile → cleared.
        assert_eq!(settings.current_profile_id, None);
        assert!(settings.tun_enable);
    }

    #[test]
    fn import_tolerates_database_without_profiles_table() {
        let dirs = test_dirs("no-table");
        let paths = test_paths(&dirs.data_dir, &dirs.source_dir);
        let conn = Connection::open(dirs.source_dir.join("database.sqlite")).unwrap();
        conn.execute_batch("CREATE TABLE other (id INTEGER);")
            .unwrap();
        drop(conn);
        write_prefs(&dirs.source_dir, &real_style_flutter_config(1));
        let store = open_store(&paths);

        let report = import_from_flclash(&paths, &store).unwrap();
        assert_eq!(report.profiles_imported, 0);
        assert!(report.settings_imported);
        assert_eq!(store.load_settings().unwrap().current_profile_id, None);
    }

    #[test]
    fn import_reads_rows_from_wal_sidecar() {
        let dirs = test_dirs("wal");
        // Build a live WAL database in a separate directory, then snapshot its
        // db + -wal + -shm files while the connection is still open (as if
        // FlClash were running) into the import source directory.
        let live = unique_dir("wal-live");
        {
            let conn = Connection::open(live.join("database.sqlite")).unwrap();
            conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;")
                .unwrap();
            conn.execute_batch(
                r#"CREATE TABLE "profiles" (
                    "id" INTEGER NOT NULL PRIMARY KEY,
                    "type" TEXT NOT NULL,
                    "label" TEXT NOT NULL,
                    "url" TEXT NOT NULL,
                    "selected_map" TEXT NOT NULL,
                    "unfold_set" TEXT NOT NULL
                );"#,
            )
            .unwrap();
            conn.execute(
                r#"INSERT INTO profiles (id, type, label, url, selected_map, unfold_set)
                   VALUES (77, 'url', 'From WAL', 'https://example.com/wal', '{}', '[]')"#,
                [],
            )
            .unwrap();
            write_profile_file(&dirs.source_dir, 77, "proxies: []\n");
            for suffix in ["", "-wal", "-shm"] {
                let from = live.join(format!("database.sqlite{suffix}"));
                if from.is_file() {
                    std::fs::copy(
                        &from,
                        dirs.source_dir.join(format!("database.sqlite{suffix}")),
                    )
                    .unwrap();
                }
            }
            // The WAL file must exist for this test to be meaningful.
            assert!(dirs.source_dir.join("database.sqlite-wal").is_file());
        }
        let _ = std::fs::remove_dir_all(&live);

        let paths = test_paths(&dirs.data_dir, &dirs.source_dir);
        write_prefs(&dirs.source_dir, &real_style_flutter_config(77));
        let store = open_store(&paths);
        let report = import_from_flclash(&paths, &store).unwrap();
        assert_eq!(
            report.profiles_imported, 1,
            "warnings: {:?}",
            report.warnings
        );
        let profile = store.get_profile(77).unwrap().unwrap();
        assert_eq!(profile.label, "From WAL");
        assert_eq!(profile.url, "https://example.com/wal");
        // Minimal schema: absent columns take their defaults.
        assert_eq!(profile.auto_update_interval_ms, DEFAULT_UPDATE_INTERVAL_MS);
        assert!(!profile.trust_inbounds);
    }

    /// Manual check against a *copy* of the developer's real FlClash data
    /// directory (read-only source). Ignored by default because it depends on
    /// the local machine's data; run with:
    /// `cargo test -p flclash-core --lib import::tests::imports_real_flclash_copy -- --ignored`
    #[test]
    #[ignore = "requires a local FlClash installation at ~/.local/share/com.follow.clash"]
    fn imports_real_flclash_copy() {
        let Some(home) = std::env::var_os("HOME") else {
            return;
        };
        let source = PathBuf::from(home).join(".local/share/com.follow.clash");
        if !source.is_dir() {
            eprintln!("skipping: {} does not exist", source.display());
            return;
        }
        let dirs = test_dirs("real");
        // Copy the real directory (read-only source) into our temp location.
        copy_dir_all(&source, &dirs.source_dir).unwrap();
        let paths = test_paths(&dirs.data_dir, &dirs.source_dir);
        let store = open_store(&paths);

        let report = import_from_flclash(&paths, &store).unwrap();
        eprintln!("report: {report:#?}");
        assert_eq!(
            report.profiles_imported, 1,
            "warnings: {:?}",
            report.warnings
        );
        assert!(report.settings_imported);
        let profiles = store.list_profiles().unwrap();
        let profile = &profiles[0];
        eprintln!("profile: {profile:#?}");
        assert_eq!(profile.id, 391_641_275_637_436_416);
        assert_eq!(profile.label, "SharkCloud");
        assert_eq!(profile.kind, ProfileType::Url);
        assert!(profile.url.starts_with("https://"));
        assert!(profile.subscription_info.is_some());
        assert!(profile.selected_map.contains_key("自动选择"));
        assert!(paths.profile_file(profile.id).is_file());
        // FlClash's cached rule-provider payloads were copied into the core
        // home at the relative paths the profile declares, so the profile can
        // apply offline on first launch.
        let ruleset = paths.home_dir.join("ruleset");
        assert!(ruleset.join("applications.yaml").is_file());
        assert!(ruleset.join("reject.yaml").is_file());
        let cached: Vec<_> = std::fs::read_dir(&ruleset)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(cached.len(), 13, "copied caches: {cached:?}");
        assert_eq!(
            std::fs::read(ruleset.join("applications.yaml")).unwrap(),
            std::fs::read(dirs.source_dir.join(
                "profiles/providers/391641275637436416/rules/b951001951c8a8176aa3d1df542c3596"
            ))
            .unwrap()
        );
        // The real profile has no proxy providers.
        assert!(!paths.home_dir.join("proxies").exists());
        let settings = store.load_settings().unwrap();
        eprintln!("settings: {settings:#?}");
        assert_eq!(settings.current_profile_id, Some(391_641_275_637_436_416));
        assert_eq!(settings.locale, Lang::Zh);
        assert_eq!(settings.mixed_port, 7890);
        assert_eq!(settings.mode, CoreMode::Rule);
        assert_eq!(settings.log_level, LogLevel::Error);
        assert_eq!(settings.delay_test_timeout_ms, 8000);
        assert_eq!(settings.tun_enable, true);
        assert_eq!(settings.tun_mtu, 9000);
        assert!(!settings.dns_override);
        assert!(settings.primary_color != 0);
        assert!(paths.geoip_path.is_file());
        assert!(paths.geosite_path.is_file());
        // A second import is a no-op.
        let second = import_from_flclash(&paths, &store).unwrap();
        assert_eq!(second.profiles_imported, 0);
        assert!(!second.settings_imported);
    }

    fn write_provider_cache(source_dir: &Path, id: i64, kind: &str, key: &str, content: &str) {
        let dir = source_dir
            .join("profiles")
            .join("providers")
            .join(id.to_string())
            .join(kind);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(md5_hex(key.as_bytes())), content).unwrap();
    }

    const PROVIDER_YAML: &str = "\
proxies: []
rule-providers:
  applications:
    type: http
    behavior: classical
    url: https://rule.example/rules/applications.txt
    path: ./ruleset/applications.yaml
    interval: 86400
  legacy:
    type: http
    behavior: domain
    url: https://rule.example/rules/legacy.txt
    path: ./ruleset/legacy.yaml
  existing:
    type: http
    behavior: domain
    url: https://rule.example/rules/existing.txt
    path: ./ruleset/existing.yaml
  inline-rules:
    type: inline
    behavior: domain
    payload:
      - example.com
  missing:
    type: http
    behavior: domain
    url: https://rule.example/rules/missing.txt
    path: ./ruleset/missing.yaml
  escape:
    type: http
    behavior: domain
    url: https://rule.example/rules/escape.txt
    path: ../escape.yaml
  absolute:
    type: http
    behavior: domain
    url: https://rule.example/rules/abs.txt
    path: /tmp/flclash-rs-provider-abs-should-not-exist.yaml
  local:
    type: file
    behavior: domain
    path: ./ruleset/local.yaml
proxy-providers:
  sub:
    type: http
    url: https://sub.example/proxies.yaml
    path: ./proxies/sub.yaml
    interval: 3600
rules:
  - MATCH,DIRECT
";

    #[test]
    fn import_copies_flclash_provider_caches_into_core_home() {
        let dirs = test_dirs("providers");
        let paths = test_paths(&dirs.data_dir, &dirs.source_dir);
        create_flclash_db(
            &dirs.source_dir,
            &[TestProfile::url(
                URL_ID,
                "SharkCloud",
                "https://example.com/sub",
                None,
            )],
        );
        write_profile_file(&dirs.source_dir, URL_ID, PROVIDER_YAML);
        write_prefs(&dirs.source_dir, &real_style_flutter_config(URL_ID));

        // Seed FlClash's confined provider caches. `applications` uses the
        // current `name@url` key; `legacy` only has the old `url` key.
        write_provider_cache(
            &dirs.source_dir,
            URL_ID,
            "rules",
            "applications@https://rule.example/rules/applications.txt",
            "payload:\n  - PROCESS-NAME,app\n",
        );
        write_provider_cache(
            &dirs.source_dir,
            URL_ID,
            "rules",
            "https://rule.example/rules/legacy.txt",
            "payload:\n  - legacy.example\n",
        );
        write_provider_cache(
            &dirs.source_dir,
            URL_ID,
            "rules",
            "existing@https://rule.example/rules/existing.txt",
            "payload:\n  - from-cache.example\n",
        );
        write_provider_cache(
            &dirs.source_dir,
            URL_ID,
            "rules",
            "rule-providers/local",
            "payload:\n  - local.example\n",
        );
        write_provider_cache(
            &dirs.source_dir,
            URL_ID,
            "rules",
            "escape@https://rule.example/rules/escape.txt",
            "payload:\n  - escape.example\n",
        );
        write_provider_cache(
            &dirs.source_dir,
            URL_ID,
            "proxies",
            "sub@https://sub.example/proxies.yaml",
            "proxies:\n  - name: p1\n    type: ss\n    server: 1.2.3.4\n    port: 443\n    cipher: aes-128-gcm\n    password: pw\n",
        );

        // An existing destination is never overwritten.
        std::fs::create_dir_all(paths.home_dir.join("ruleset")).unwrap();
        std::fs::write(paths.home_dir.join("ruleset/existing.yaml"), "keep-me").unwrap();
        let absolute = PathBuf::from("/tmp/flclash-rs-provider-abs-should-not-exist.yaml");
        let _ = std::fs::remove_file(&absolute);
        write_provider_cache(
            &dirs.source_dir,
            URL_ID,
            "rules",
            "absolute@https://rule.example/rules/abs.txt",
            "payload:\n  - abs.example\n",
        );

        let store = open_store(&paths);
        let report = import_from_flclash(&paths, &store).unwrap();
        assert_eq!(report.profiles_imported, 1);
        assert!(
            !report
                .warnings
                .iter()
                .any(|warning| warning.contains("cached provider")
                    || warning.contains("provider cache")),
            "unexpected provider warnings: {:?}",
            report.warnings
        );

        let ruleset = paths.home_dir.join("ruleset");
        assert_eq!(
            std::fs::read_to_string(ruleset.join("applications.yaml")).unwrap(),
            "payload:\n  - PROCESS-NAME,app\n"
        );
        assert_eq!(
            std::fs::read_to_string(ruleset.join("legacy.yaml")).unwrap(),
            "payload:\n  - legacy.example\n"
        );
        assert_eq!(
            std::fs::read_to_string(ruleset.join("local.yaml")).unwrap(),
            "payload:\n  - local.example\n"
        );
        assert_eq!(
            std::fs::read_to_string(paths.home_dir.join("proxies/sub.yaml")).unwrap(),
            "proxies:\n  - name: p1\n    type: ss\n    server: 1.2.3.4\n    port: 443\n    cipher: aes-128-gcm\n    password: pw\n"
        );
        // Existing files are kept; `..` paths are not relocated; a missing
        // cache is simply skipped; inline providers are ignored.
        assert_eq!(
            std::fs::read_to_string(ruleset.join("existing.yaml")).unwrap(),
            "keep-me"
        );
        assert!(!dirs.data_dir.join("escape.yaml").exists());
        assert!(!ruleset.join("missing.yaml").exists());
        assert!(!absolute.exists());

        // The profile file itself is untouched: it keeps its relative paths.
        let stored = std::fs::read_to_string(paths.profile_file(URL_ID)).unwrap();
        assert!(stored.contains("path: ./ruleset/applications.yaml"));
    }

    #[test]
    fn import_skips_provider_caches_for_unimported_profiles() {
        let dirs = test_dirs("providers-skip");
        let paths = test_paths(&dirs.data_dir, &dirs.source_dir);
        // A URL profile whose YAML file is missing is still imported (it can be
        // refreshed later), but there is no provider section to migrate.
        create_flclash_db(
            &dirs.source_dir,
            &[TestProfile::url(
                URL_ID,
                "SharkCloud",
                "https://example.com/sub",
                None,
            )],
        );
        write_prefs(&dirs.source_dir, &real_style_flutter_config(URL_ID));
        write_provider_cache(
            &dirs.source_dir,
            URL_ID,
            "rules",
            "applications@https://rule.example/rules/applications.txt",
            "payload:\n  - PROCESS-NAME,app\n",
        );
        let store = open_store(&paths);
        let report = import_from_flclash(&paths, &store).unwrap();
        assert_eq!(report.profiles_imported, 1);
        assert!(!paths.home_dir.join("ruleset").exists());
    }

    #[test]
    fn md5_hex_matches_rfc_vectors_and_flclash_cache_names() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            md5_hex(b"message digest"),
            "f96b697d7cb7938d525a2f31aaf161d0"
        );
        // Real FlClash provider cache file name:
        // profiles/providers/<id>/rules/b951001951c8a8176aa3d1df542c3596
        assert_eq!(
            md5_hex(b"applications@https://rule.dy.moeazusa.app/rules/applications.txt"),
            "b951001951c8a8176aa3d1df542c3596"
        );
    }

    #[test]
    fn home_relative_provider_path_keeps_only_safe_relative_paths() {
        assert_eq!(
            home_relative_provider_path("./ruleset/apple.yaml"),
            Some(PathBuf::from("ruleset/apple.yaml"))
        );
        assert_eq!(
            home_relative_provider_path("ruleset/./apple.yaml"),
            Some(PathBuf::from("ruleset/apple.yaml"))
        );
        assert_eq!(home_relative_provider_path("../escape.yaml"), None);
        assert_eq!(
            home_relative_provider_path("ruleset/../../escape.yaml"),
            None
        );
        assert_eq!(home_relative_provider_path("/abs/apple.yaml"), None);
        assert_eq!(home_relative_provider_path("./"), None);
    }

    fn copy_dir_all(from: &Path, to: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(to)?;
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            let file_type = entry.file_type()?;
            let destination = to.join(entry.file_name());
            if file_type.is_dir() {
                // Skip directories not needed for the import.
                if entry.file_name() == "temp" || entry.file_name() == "rule-set-cache" {
                    continue;
                }
                copy_dir_all(&entry.path(), &destination)?;
            } else if file_type.is_file() {
                std::fs::copy(entry.path(), &destination)?;
            }
        }
        Ok(())
    }

    #[test]
    fn import_handles_double_encoded_json_columns() {
        let dirs = test_dirs("double-json");
        let paths = test_paths(&dirs.data_dir, &dirs.source_dir);
        write_profile_file(&dirs.source_dir, 5, "proxies: []\n");
        let profile = TestProfile {
            id: 5,
            kind: "url",
            label: "Encoded",
            url: "https://example.com/encoded",
            age_secret_key: None,
            last_update_date: Some(42),
            extend_type: "standard",
            script_id: None,
            match_target: None,
            exit_targets: None,
            auto_update_duration_millis: 86_400_000,
            subscription_info: Some(r#""{\"upload\":1,\"download\":2,\"total\":3,\"expire\":4}""#),
            auto_update: 1,
            trust_inbounds: 0,
            selected_map: r#""{\"G\":\"n\"}""#,
            unfold_set: r#""[\"G\"]""#,
            order: None,
            overrides: None,
        };
        create_flclash_db(&dirs.source_dir, &[profile]);
        write_prefs(&dirs.source_dir, &real_style_flutter_config(5));
        let store = open_store(&paths);

        let report = import_from_flclash(&paths, &store).unwrap();
        assert_eq!(
            report.profiles_imported, 1,
            "warnings: {:?}",
            report.warnings
        );
        let imported = store.get_profile(5).unwrap().unwrap();
        let info = imported.subscription_info.unwrap();
        assert_eq!(
            (info.upload, info.download, info.total, info.expire),
            (1, 2, 3, 4)
        );
        assert_eq!(
            imported.selected_map.get("G").map(String::as_str),
            Some("n")
        );
        assert_eq!(imported.unfold_set, vec!["G".to_string()]);
    }
}
